//! Detached Elixir/IEx launcher compatible with OTP's `run_erl`/`to_erl`
//! pipe protocol.

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::OwnedFd;
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use rustix::process::{Pid, Signal, kill_process, kill_process_group, setsid};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use signal_hook::consts::signal::{SIGINT, SIGTERM, SIGWINCH};
use signal_hook::iterator::Signals;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::{EXIT_SUCCESS, EXIT_USAGE};

/// Program name under which this executable re-runs itself as the detached
/// `--pipe-to` supervisor.
pub(super) const SUPERVISOR_PROGRAM: &str = "dreamvm-pipe-supervisor";
/// Program name under which the supervisor re-runs this executable to give the
/// supervised VM its PTY as controlling terminal.
pub(super) const PTY_EXEC_PROGRAM: &str = "dreamvm-pty-exec";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
// How long an attached client may take to drain queued output once the VM is
// gone, matching run_erl's post-exit `alarm(5)` (run_erl.c:568-588).
const FINAL_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CLIENT_BACKLOG: usize = 1024 * 1024;
const MAX_CONTROL_FRAME: usize = 8192;
const DEFAULT_LOG_GENERATIONS: usize = 5;
const MIN_LOG_GENERATIONS: usize = 2;
const MAX_LOG_GENERATIONS: usize = 1000;
const DEFAULT_LOG_MAX_SIZE: usize = 100_000;
const MIN_LOG_MAX_SIZE: usize = 1000;
const MAX_LOG_MAX_SIZE: usize = 1 << 30;
// run_erl heartbeat defaults (erts/etc/unix/run_erl.c:123-126). `alive` is how
// long the log may sit idle before an `ALIVE` timestamp is written; `activity`
// is the idle threshold that stamps a plain marker when traffic resumes.
const DEFAULT_LOG_ALIVE_MINUTES: u64 = 15;
const DEFAULT_LOG_ACTIVITY_MINUTES: u64 = 5;
/// The most minutes whose seconds fit run_erl's C `int` arithmetic
/// (`i32::MAX / 60`).
const MAX_LOG_ALIVE_MINUTES: u64 = 35_791_394;
const DEFAULT_LOG_ALIVE_FORMAT: &str = "%a %b %e %T %Z %Y";
// run_erl's ALIVE_BUFFSIZ: the largest strftime format string it accepts, and
// the size of the buffer a rendered timestamp has to fit with its terminator.
const ALIVE_BUFFSIZ: usize = 256;
const MAX_LOG_ALIVE_FORMAT: usize = ALIVE_BUFFSIZ;
// run_erl's fallback when strftime cannot render the format (run_erl.c:605).
const ALIVE_FORMAT_FALLBACK: &str =
    "(could not format time in 256 positions with current format string.)";
const POLL_INTERVAL: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 100_000_000,
};
/// Poll timeout for the post-exit drain: report what is readable right now and
/// return, never wait for more.
const POLL_NOW: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 0,
};

/// Where the supervisor puts the FIFO pair `to_erl` attaches to.
///
/// `run_erl` decides between the two on the trailing `/` of its first operand
/// (run_erl.c:330-356). Elixir's `--pipe-to` only ever asks for the directory
/// form; the explicit form exists because `run_erl` accepts it.
#[derive(Clone, Debug, Eq, PartialEq)]
enum PipeTarget {
    /// `PIPE_DIR/`: allocate the next free `erlang.pipe.<N>` in the directory.
    Directory(PathBuf),
    /// An explicit pipe base name: `<base>.r` and `<base>.w` verbatim.
    Named(PathBuf),
}

impl PipeTarget {
    /// Classify `run_erl`'s first operand. The trailing `/` is the only
    /// discriminator run_erl uses, and it is applied to the raw string, not to
    /// a canonicalized path.
    fn parse(raw: &str) -> Self {
        if raw.ends_with('/') {
            Self::Directory(PathBuf::from(raw))
        } else {
            Self::Named(PathBuf::from(raw))
        }
    }

    /// The private-invocation token that reconstructs this target.
    fn mode(&self) -> &'static str {
        match self {
            Self::Directory(_) => "dir",
            Self::Named(_) => "pipe",
        }
    }

    fn path(&self) -> &Path {
        match self {
            Self::Directory(path) | Self::Named(path) => path,
        }
    }
}

/// Whether `run_erl` detaches from the caller's terminal.
///
/// `-daemon` selects [`LaunchMode::Daemon`], run_erl's double-fork detach
/// (run_erl.c:1176-1212). Without it run_erl stays in the foreground and the
/// shell blocks until the supervised VM exits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LaunchMode {
    Daemon,
    Foreground,
}

impl LaunchMode {
    /// Whether the supervisor leaves its caller's session: only a daemon does
    /// (run_erl.c:1189). A foreground run stays in its caller's process group.
    fn detaches_session(self) -> bool {
        self == Self::Daemon
    }

    /// The private-invocation token that reconstructs this mode.
    fn token(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::Foreground => "foreground",
        }
    }
}

/// Re-execute this application as a supervisor and wait until it has created
/// the PTY, FIFO pair, log, and VM child.
///
/// In [`LaunchMode::Daemon`] the caller returns as soon as startup is
/// confirmed and the supervisor owns the child lifecycle. In
/// [`LaunchMode::Foreground`] the caller waits for the supervisor to finish
/// and reports its exit status, which is what a foreground `run_erl` does.
pub(super) fn launch(
    tool: &str,
    pipe_dir: PathBuf,
    log_dir: PathBuf,
    child_args: Vec<String>,
) -> ExitCode {
    launch_target(
        tool,
        PipeTarget::Directory(pipe_dir),
        log_dir,
        child_args,
        LaunchMode::Daemon,
    )
}

fn launch_target(
    tool: &str,
    target: PipeTarget,
    log_dir: PathBuf,
    child_args: Vec<String>,
    mode: LaunchMode,
) -> ExitCode {
    let ready_dir = match tempfile::Builder::new()
        .prefix("dreamvm-pipe-to-")
        .tempdir()
    {
        Ok(dir) => dir,
        Err(error) => {
            return launch_error(tool, format!("cannot create readiness directory: {error}"));
        }
    };
    let ready_path = ready_dir.path().join("ready.sock");
    let listener = match std::os::unix::net::UnixListener::bind(&ready_path) {
        Ok(listener) => listener,
        Err(error) => {
            return launch_error(tool, format!("cannot create readiness socket: {error}"));
        }
    };
    if let Err(error) = listener.set_nonblocking(true) {
        return launch_error(tool, format!("cannot configure readiness socket: {error}"));
    }

    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => return launch_error(tool, format!("cannot locate this executable: {error}")),
    };
    let mut command = Command::new(executable);
    command
        .arg0(SUPERVISOR_PROGRAM)
        .arg(tool)
        .arg(target.mode())
        .arg(target.path())
        .arg(&log_dir)
        .arg(&ready_path)
        .arg(mode.token())
        .arg("--")
        .args(child_args)
        .stdin(Stdio::null());
    match mode {
        // run_erl's daemon_init closes every descriptor and reopens the three
        // standard ones on /dev/null (run_erl.c:1194-1205).
        LaunchMode::Daemon => {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }
        // A foreground run_erl keeps the caller's streams, so its diagnostics
        // reach the terminal rather than syslog (run_erl.c:1216-1250).
        LaunchMode::Foreground => {
            command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        }
    }
    // A foreground launcher is the process its caller signals, and its
    // supervisor has to hear of it. The handlers go in before the spawn so no
    // signal can find the launcher without them.
    let relay = match mode {
        LaunchMode::Foreground => match SignalRelay::install() {
            Ok(relay) => Some(relay),
            Err(error) => {
                return launch_error(tool, format!("cannot install signal handlers: {error}"));
            }
        },
        LaunchMode::Daemon => None,
    };
    let mut supervisor = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return launch_error(tool, format!("cannot start detached supervisor: {error}"));
        }
    };

    match await_ready(&listener, &mut supervisor, relay.as_ref()) {
        Ok(()) => match mode {
            LaunchMode::Daemon => ExitCode::from(EXIT_SUCCESS),
            LaunchMode::Foreground => wait_for_supervisor(tool, supervisor, relay.as_ref()),
        },
        Err(detail) => {
            // The supervisor is gone, and a forced stop may have kept it from
            // retiring the FIFOs it made.
            for problem in retire_recorded_pipes(ready_dir.path()) {
                eprintln!("dreamvm: {tool}: {problem}");
            }
            launch_error(tool, detail)
        }
    }
}

/// Forwards the `SIGINT`/`SIGTERM` that reach a foreground launcher to its
/// supervisor.
///
/// A foreground `run_erl` is the process whose id its caller knows, so a
/// signal sent to that id alone has to stop the supervised VM as well. The
/// supervisor turns the signal into an orderly stop that retires its FIFO
/// pair; a terminal's group delivery reaches it directly too, which is
/// harmless because the stop request is a flag.
struct SignalRelay {
    pending: Arc<AtomicUsize>,
    handlers: Vec<signal_hook::SigId>,
}

impl SignalRelay {
    fn install() -> std::io::Result<Self> {
        let pending = Arc::new(AtomicUsize::new(0));
        let mut relay = Self {
            pending: Arc::clone(&pending),
            handlers: Vec::new(),
        };
        // A failure part way drops `relay`, which unregisters what was added.
        for signal in [SIGINT, SIGTERM] {
            relay.handlers.push(signal_hook::flag::register_usize(
                signal,
                Arc::clone(&pending),
                signal as usize,
            )?);
        }
        Ok(relay)
    }

    /// Pass a signal received since the last call on to `supervisor`.
    fn forward(&self, supervisor: &Child) {
        let signal = match self.pending.swap(0, Ordering::AcqRel) {
            0 => return,
            received if received == SIGINT as usize => Signal::INT,
            _ => Signal::TERM,
        };
        if let Some(pid) = i32::try_from(supervisor.id()).ok().and_then(Pid::from_raw) {
            let _ = kill_process(pid, signal);
        }
    }
}

impl Drop for SignalRelay {
    /// Withdraw the handlers, which are process-wide, so a relay does not
    /// outlive its launch.
    fn drop(&mut self) {
        for handler in self.handlers.drain(..) {
            signal_hook::low_level::unregister(handler);
        }
    }
}

/// How long a startup status read blocks before the launcher checks for a
/// signal to forward.
const READY_READ_SLICE: Duration = Duration::from_millis(50);

/// The most bytes of startup status the launcher reads: a diagnostic is a line
/// or two, so a supervisor that sends more is not behaving as one.
const MAX_READY_MESSAGE: usize = 64 * 1024;

/// Wait for the supervisor's startup status. `Err` carries the diagnostic and
/// means the supervisor has exited or been stopped.
fn await_ready(
    listener: &std::os::unix::net::UnixListener,
    supervisor: &mut Child,
    relay: Option<&SignalRelay>,
) -> Result<(), String> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Some(relay) = relay {
            relay.forward(supervisor);
        }
        match listener.accept() {
            Ok((stream, _)) => return read_ready_status(stream, supervisor, relay, deadline),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => {
                stop_supervisor(supervisor);
                return Err(format!("cannot accept supervisor status: {error}"));
            }
        }

        match supervisor.try_wait() {
            Ok(Some(status)) => {
                return Err(format!(
                    "detached supervisor exited before startup completed ({status})"
                ));
            }
            Ok(None) => {}
            Err(error) => return Err(format!("cannot inspect detached supervisor: {error}")),
        }
        if Instant::now() >= deadline {
            stop_supervisor(supervisor);
            return Err("timed out waiting for detached supervisor".to_string());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Read the status an accepted supervisor connection carries, within what is
/// left of the startup deadline and [`MAX_READY_MESSAGE`] bytes.
fn read_ready_status(
    mut stream: std::os::unix::net::UnixStream,
    supervisor: &mut Child,
    relay: Option<&SignalRelay>,
    deadline: Instant,
) -> Result<(), String> {
    let mut message = Vec::new();
    let mut chunk = [0_u8; 1024];
    let failure = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break Some("timed out reading supervisor status".to_string());
        }
        if let Some(relay) = relay {
            relay.forward(supervisor);
        }
        if let Err(error) = stream.set_read_timeout(Some(remaining.min(READY_READ_SLICE))) {
            break Some(format!("cannot bound the supervisor status read: {error}"));
        }
        match stream.read(&mut chunk) {
            Ok(0) => break None,
            Ok(count) => {
                let room = MAX_READY_MESSAGE - message.len();
                message.extend_from_slice(&chunk[..count.min(room)]);
                if count >= room {
                    break None;
                }
            }
            // A slice that elapsed: loop to forward any signal and recheck
            // the deadline.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => break Some(format!("cannot read supervisor status: {error}")),
        }
    };
    if let Some(failure) = failure {
        stop_supervisor(supervisor);
        return Err(failure);
    }
    if message == b"ok\n" {
        return Ok(());
    }
    // The supervisor reported a failure and is leaving. Give it a bounded
    // time to do so before forcing the matter.
    if !wait_bounded(supervisor, SUPERVISOR_STOP_GRACE) {
        stop_supervisor(supervisor);
    }
    let message = String::from_utf8_lossy(&message);
    Err(message
        .strip_prefix("error\n")
        .unwrap_or("detached supervisor failed without a diagnostic")
        .trim_end()
        .to_string())
}

/// How long a supervisor that has not reported ready is given to unwind after
/// `SIGTERM` before it is killed, and how long a reap may then take.
const SUPERVISOR_STOP_GRACE: Duration = Duration::from_secs(5);

/// Poll for `supervisor` to exit for at most `grace`. Returns whether it has.
fn wait_bounded(supervisor: &mut Child, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    loop {
        if matches!(supervisor.try_wait(), Ok(Some(_))) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Stop a supervisor that did not complete startup. `SIGTERM` first: the
/// supervisor owns the FIFO pair it created, and only an orderly exit retires
/// it. `SIGKILL` follows only when it does not exit within
/// [`SUPERVISOR_STOP_GRACE`] (it can be stuck in a system call). The pair it
/// made stays behind then, and the launcher retires it from the supervisor's
/// record ([`retire_recorded_pipes`]). The reap after `SIGKILL` is bounded
/// too, so a process stuck in the kernel cannot hold the launcher.
fn stop_supervisor(supervisor: &mut Child) {
    if let Some(pid) = i32::try_from(supervisor.id()).ok().and_then(Pid::from_raw) {
        let _ = kill_process(pid, Signal::TERM);
        if wait_bounded(supervisor, SUPERVISOR_STOP_GRACE) {
            return;
        }
    }
    let _ = supervisor.kill();
    wait_bounded(supervisor, SUPERVISOR_STOP_GRACE);
}

/// Run OTP's `run_erl [-daemon] (pipe_name|pipe_dir/) log_dir COMMAND`
/// launcher on the same PTY, FIFO, and rotating-log implementation used by
/// Elixir's `--pipe-to`.
///
/// `run_erl` executes its command operand through `/bin/sh -c` and hands any
/// further operands to that shell as its positional parameters
/// (run_erl.c::exec_shell). The generated Elixir release launcher relies on
/// that exact command-string contract.
///
/// Both of run_erl's dimensions are covered. `-daemon` detaches; without it
/// run_erl stays in the foreground and the caller blocks until the supervised
/// VM exits. A first operand ending in `/` names a directory in which the next
/// free `erlang.pipe.<N>` pair is allocated; any other first operand is an
/// explicit pipe base name used verbatim.
pub(super) fn run_run_erl(argv0: &OsStr, args: &[String]) -> ExitCode {
    // run_erl.c:255-258 prints the usage and exits 1 for anything shorter than
    // pipe, log, and command; the `-daemon` prefix is tested at argv[1] only.
    let (mode, operands) = match args.split_first() {
        Some((flag, rest)) if flag == "-daemon" => (LaunchMode::Daemon, rest),
        _ => (LaunchMode::Foreground, args),
    };
    let [pipe, log, command @ ..] = operands else {
        return run_erl_usage(argv0);
    };
    if command.is_empty() {
        return run_erl_usage(argv0);
    }
    launch_target(
        "run_erl",
        PipeTarget::parse(pipe),
        PathBuf::from(log),
        command.to_vec(),
        mode,
    )
}

/// run_erl.c:1249-1252 -- the usage text and its exit-1 contract. run_erl
/// names itself with `argv[0]` verbatim, path included, whatever bytes it holds.
fn run_erl_usage(argv0: &OsStr) -> ExitCode {
    let mut text = b"Usage: ".to_vec();
    text.extend_from_slice(argv0.as_bytes());
    text.extend_from_slice(
        b" (pipe_name|pipe_dir/) log_dir \"command [parameters ...]\"\n\
          \nYou may also set the environment variables RUN_ERL_LOG_GENERATIONS\n\
          and RUN_ERL_LOG_MAXSIZE to the number of log files to use and the\n\
          size of the log file when to switch to the next log file\n",
    );
    // A failed write to a closed stderr changes nothing: the status is the contract.
    let _ = std::io::stderr().write_all(&text);
    ExitCode::FAILURE
}

/// Wait for a foreground supervisor and reproduce its exit status.
///
/// A foreground `run_erl` returns only when the supervised VM is gone, and on
/// Linux that arrives as `EIO` from the PTY master, which run_erl reports as
/// `Erlang closed the connection.` and exits 1 (run_erl.c:653-666). The
/// supervisor prints that line itself, so this only forwards the status.
fn wait_for_supervisor(tool: &str, mut supervisor: Child, relay: Option<&SignalRelay>) -> ExitCode {
    match supervisor_exit_status(&mut supervisor, relay) {
        Ok(status) if status.success() => ExitCode::from(EXIT_SUCCESS),
        Ok(status) => ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1)),
        Err(error) => launch_error(tool, format!("cannot wait for supervisor: {error}")),
    }
}

/// Wait for `supervisor` to exit, handing it any `SIGINT`/`SIGTERM` the
/// launcher receives meanwhile.
fn supervisor_exit_status(
    supervisor: &mut Child,
    relay: Option<&SignalRelay>,
) -> std::io::Result<std::process::ExitStatus> {
    let Some(relay) = relay else {
        return supervisor.wait();
    };
    loop {
        relay.forward(supervisor);
        if let Some(status) = supervisor.try_wait()? {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Attach standard input and output to the newest `run_erl` FIFO pair in a
/// directory, or to an explicit FIFO basename. This follows OTP's version-1
/// handshake and forwards terminal-size changes. Ctrl-D detaches without
/// stopping the VM; Ctrl-C and SIGINT follow OTP's break path.
pub(super) fn run_to_erl(argv0: &OsStr, args: &[String]) -> ExitCode {
    let (force, pipe) = match parse_to_erl_args(args) {
        Ok(parsed) => parsed,
        Err(refusal) => {
            let _ = std::io::stderr().write_all(&refusal.text(argv0));
            return ExitCode::FAILURE;
        }
    };

    let requested = pipe.unwrap_or("/tmp/");
    let base = match resolve_to_erl_pipe(requested) {
        Ok(base) => base,
        Err(error) => {
            eprintln!("dreamvm: to_erl: {error}");
            return ExitCode::FAILURE;
        }
    };
    match attach_to_erl(&base, force) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dreamvm: to_erl: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Why `to_erl` refuses its command line before opening a pipe.
#[derive(Debug, Eq, PartialEq)]
enum ToErlRefusal {
    /// `-h...`: print the usage.
    Usage,
    /// Any other leading switch, named as given.
    InvalidOption(String),
}

impl ToErlRefusal {
    /// The standard-error bytes. The usage names the program with `argv[0]`
    /// verbatim (to_erl.c `usage`), whatever bytes it holds.
    fn text(&self, argv0: &OsStr) -> Vec<u8> {
        match self {
            Self::Usage => {
                let mut text = b"Usage: ".to_vec();
                text.extend_from_slice(argv0.as_bytes());
                text.extend_from_slice(
                    b" [-h|-F] [pipe_name|pipe_dir/]\n\
                      \t-h\tThis help text.\n\
                      \t-F\tForce connection even though pipe is locked by other to_erl process.\n",
                );
                text
            }
            Self::InvalidOption(option) => format!("Invalid option '{option}'\n").into_bytes(),
        }
    }
}

/// to_erl.c's `main` looks at the first argument only: `-h...` prints the
/// usage, `-F...` forces the connection, and any other leading switch is
/// refused as an invalid option before a pipe is opened. The next argument, if
/// any, names the pipe, whatever it looks like.
fn parse_to_erl_args(args: &[String]) -> Result<(bool, Option<&str>), ToErlRefusal> {
    let Some(first) = args.first().filter(|arg| arg.starts_with('-')) else {
        return Ok((false, args.first().map(String::as_str)));
    };
    let force = match first.as_bytes().get(1) {
        Some(b'h') => return Err(ToErlRefusal::Usage),
        Some(b'F') => true,
        _ => return Err(ToErlRefusal::InvalidOption(first.clone())),
    };
    Ok((force, args.get(1).map(String::as_str)))
}

fn resolve_to_erl_pipe(requested: &str) -> Result<PathBuf, String> {
    if !requested.ends_with('/') {
        return Ok(PathBuf::from(requested));
    }
    let directory = Path::new(requested);
    let entries = std::fs::read_dir(directory)
        .map_err(|error| format!("cannot access pipe directory {requested}: {error}"))?;
    let highest = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter_map(|name| {
            name.strip_prefix("erlang.pipe.")?
                .strip_suffix(".r")?
                .parse::<u64>()
                .ok()
        })
        .max();
    let name = highest
        .map(|number| format!("erlang.pipe.{number}"))
        .unwrap_or_else(|| "erlang.pipe".to_owned());
    Ok(directory.join(name))
}

fn attach_to_erl(base: &Path, force: bool) -> Result<(), String> {
    let output_path = PathBuf::from(format!("{}.r", base.display()));
    let input_path = PathBuf::from(format!("{}.w", base.display()));

    if open(
        &output_path,
        OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .is_ok()
        && !force
    {
        return Err(format!(
            "another to_erl process is already attached to {}",
            base.display()
        ));
    }

    let output = open(
        &output_path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| format!("no running Erlang on pipe {}: {error}", base.display()))?;
    let input = open(
        &input_path,
        OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| format!("no running Erlang on pipe {}: {error}", base.display()))?;

    let stdin = rustix::stdio::stdin();
    let stdout = rustix::stdio::stdout();
    // Install handlers before changing the terminal. Rust drops locals in
    // reverse declaration order, so the mode guard below restores the terminal
    // before these handlers are unregistered on every return or unwind.
    let mut signals = Signals::new([SIGINT, SIGWINCH])
        .map_err(|error| format!("cannot install terminal signal handlers: {error}"))?;
    let _terminal_mode = TerminalModeGuard::install(stdin)?;

    eprintln!("Attaching to {} (^D to exit)\n", base.display());
    write_fd_all(&input, b"\x1bl")?;

    (|| {
        // The protocol level both ends agreed on; `None` until the banner (or
        // its absence) settles it.
        let mut protocol: Option<u32> = None;
        let mut negotiation = OutputNegotiation::default();
        let mut buffer = [0_u8; 8192];
        let started = Instant::now();
        loop {
            for signal in signals.pending() {
                match signal {
                    SIGINT => {
                        eprint!("[Break]\n\r");
                        write_fd_all(&input, b"\x03")?;
                    }
                    SIGWINCH if resize_enabled(protocol) => send_window_size(stdin, &input)?,
                    SIGWINCH => {}
                    _ => unreachable!("only SIGINT and SIGWINCH are registered"),
                }
            }

            let (stdin_events, output_events) = {
                let mut fds = [
                    PollFd::new(&stdin, PollFlags::IN | PollFlags::HUP | PollFlags::ERR),
                    PollFd::new(&output, PollFlags::IN | PollFlags::HUP | PollFlags::ERR),
                ];
                match poll(&mut fds, Some(&POLL_INTERVAL)) {
                    Ok(_) => {}
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(format!("pipe poll failed: {error}")),
                }
                (fds[0].revents(), fds[1].revents())
            };

            if stdin_events.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR) {
                match rustix::io::read(stdin, &mut buffer) {
                    Ok(0) => {
                        eprintln!("[EOF]\r");
                        return Ok(());
                    }
                    Ok(count) => {
                        let bytes = &buffer[..count];
                        if let Some(end) = bytes.iter().position(|byte| *byte == 0x04) {
                            write_fd_all(&input, &bytes[..end])?;
                            eprintln!("[Quit]\r");
                            return Ok(());
                        }
                        write_fd_all(&input, bytes)?;
                    }
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(format!("cannot read standard input: {error}")),
                }
            }

            if output_events.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR) {
                match rustix::io::read(&output, &mut buffer) {
                    // Nothing has arrived and the writer may not have opened its
                    // end yet: keep waiting for the banner.
                    Ok(0)
                        if protocol.is_none()
                            && negotiation.is_empty()
                            && started.elapsed() < READY_TIMEOUT => {}
                    Ok(0) => {
                        // Output already read but not yet classified is still
                        // the server's output.
                        write_fd_all(stdout, &negotiation.finish())?;
                        eprintln!("[End]\r");
                        return Ok(());
                    }
                    Ok(count) if protocol.is_none() => match negotiation.push(&buffer[..count]) {
                        NegotiationStep::Pending => {}
                        NegotiationStep::Plain(output) => {
                            // to_erl.c:572: a run_erl without a version banner
                            // is protocol 0.
                            eprintln!(
                                "run_erl has different version, using common protocol level 0"
                            );
                            write_fd_all(stdout, &output)?;
                            protocol = Some(0);
                        }
                        NegotiationStep::Banner { high, low, rest } => {
                            let Some(common) = common_protocol_version(high, low) else {
                                eprintln!(
                                    "Incompatible versions: to_erl=v{TO_ERL_HIGH_VERSION}-{TO_ERL_LOW_VERSION} run_erl=v{high}-{low}"
                                );
                                return Ok(());
                            };
                            write_fd_all(
                                &input,
                                format!("\x1b_version={common}\x1b\\").as_bytes(),
                            )?;
                            if high != TO_ERL_HIGH_VERSION {
                                eprintln!(
                                    "run_erl has different version, using common protocol level {common}"
                                );
                            }
                            if resize_enabled(Some(common)) {
                                send_window_size(stdin, &input)?;
                            }
                            write_fd_all(stdout, &rest)?;
                            protocol = Some(common);
                        }
                    },
                    Ok(count) => write_fd_all(stdout, &buffer[..count])?,
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(format!("cannot read output pipe: {error}")),
                }
            }
        }
    })()
}

/// Window-size control frames exist from protocol level 1 (`to_erl.c` sends
/// them only once `protocol_ver >= 1`); an older or banner-less `run_erl`
/// would take them as terminal input.
fn resize_enabled(protocol: Option<u32>) -> bool {
    protocol.is_some_and(|level| level >= 1)
}

/// The protocol versions `to_erl` speaks (`run_erl.h`: `RUN_ERL_HI_VER`,
/// `RUN_ERL_LO_VER`).
const TO_ERL_HIGH_VERSION: u32 = 1;
const TO_ERL_LOW_VERSION: u32 = 0;

/// The banner every `run_erl` that negotiates versions opens a session with:
/// `[run_erl v<high>-<low>]` on a line of its own.
const BANNER_PREFIX: &[u8] = b"[run_erl v";
/// Output that has not formed a banner by this length is plain output.
const BANNER_LIMIT: usize = 128;

/// What the first output of a session turned out to be.
#[derive(Debug, Eq, PartialEq)]
enum NegotiationStep {
    /// Too little has arrived to tell a banner from plain output.
    Pending,
    /// Not a banner: all of it, from the first byte, is output for the terminal.
    Plain(Vec<u8>),
    /// A banner naming the peer's version interval, and the output after it.
    Banner { high: u32, low: u32, rest: Vec<u8> },
}

/// Classifies the first output of a session (`to_erl.c::version_handshake`).
///
/// Output that cannot be the start of a banner is released at once, so a plain
/// prompt is never held back waiting for a banner that is not coming. Whatever
/// is held when the stream ends is handed back by [`Self::finish`].
#[derive(Debug, Default)]
struct OutputNegotiation {
    held: Vec<u8>,
}

impl OutputNegotiation {
    fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    fn push(&mut self, bytes: &[u8]) -> NegotiationStep {
        self.held.extend_from_slice(bytes);
        let compared = self.held.len().min(BANNER_PREFIX.len());
        if self.held[..compared] != BANNER_PREFIX[..compared] {
            return NegotiationStep::Plain(std::mem::take(&mut self.held));
        }
        if self.held.len() < BANNER_PREFIX.len() {
            return NegotiationStep::Pending;
        }
        // Release the bytes as soon as one of them rules a banner out, so a
        // prompt that merely starts like one is not held until the limit.
        if !interval_still_possible(&self.held[BANNER_PREFIX.len()..]) {
            return NegotiationStep::Plain(std::mem::take(&mut self.held));
        }
        let Some(end) = self.held.windows(2).position(|pair| pair == b"]\n") else {
            return if self.held.len() > BANNER_LIMIT {
                NegotiationStep::Plain(std::mem::take(&mut self.held))
            } else {
                NegotiationStep::Pending
            };
        };
        match parse_interval(&self.held[BANNER_PREFIX.len()..end]) {
            Some((high, low)) => {
                let rest = self.held.split_off(end + 2);
                self.held.clear();
                NegotiationStep::Banner { high, low, rest }
            }
            None => NegotiationStep::Plain(std::mem::take(&mut self.held)),
        }
    }

    /// The output still held when the stream ends, as plain output.
    fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.held)
    }
}

/// Whether `text`, the bytes after the banner prefix, can still grow into
/// `<high>-<low>` followed by anything: digits, `-`, digits, each number
/// within a `u32`. A run that has already overflowed only gets longer, so it
/// cannot become an interval.
fn interval_still_possible(text: &[u8]) -> bool {
    fn fits(digits: &[u8]) -> bool {
        digits.is_empty() || std::str::from_utf8(digits).is_ok_and(|n| n.parse::<u32>().is_ok())
    }
    let high = text.iter().take_while(|byte| byte.is_ascii_digit()).count();
    if !fits(&text[..high]) {
        return false;
    }
    let Some(&after_high) = text.get(high) else {
        return true;
    };
    if high == 0 || after_high != b'-' {
        return false;
    }
    let low = &text[high + 1..];
    let low_digits = low.iter().take_while(|byte| byte.is_ascii_digit()).count();
    (low.is_empty() || low_digits > 0) && fits(&low[..low_digits])
}

/// The highest protocol version both ends speak, or `None` when `run_erl`'s
/// interval does not overlap `to_erl`'s (`to_erl.c::version_handshake`). Its
/// highest version is never below our lowest, which is the least a `u32` holds.
fn common_protocol_version(high: u32, low: u32) -> Option<u32> {
    (low <= TO_ERL_HIGH_VERSION).then(|| high.min(TO_ERL_HIGH_VERSION))
}

/// `<high>-<low>` at the start of `text`, as `sscanf("%u-%u")` reads it: the
/// two numbers matter and whatever follows them does not.
fn parse_interval(text: &[u8]) -> Option<(u32, u32)> {
    fn number(text: &[u8]) -> Option<(u32, &[u8])> {
        let digits = text.iter().take_while(|byte| byte.is_ascii_digit()).count();
        let (digits, rest) = text.split_at(digits);
        Some((std::str::from_utf8(digits).ok()?.parse().ok()?, rest))
    }
    let (high, rest) = number(text)?;
    let (low, _) = number(rest.strip_prefix(b"-")?)?;
    Some((high, low))
}

fn send_window_size(terminal: impl AsFd, input: impl AsFd) -> Result<(), String> {
    if let Ok(size) = rustix::termios::tcgetwinsize(terminal) {
        write_fd_all(
            input,
            format!("\x1b_winsize={},{}\x1b\\", size.ws_col, size.ws_row).as_bytes(),
        )?;
    }
    Ok(())
}

/// Restores the caller's terminal on every ordinary/error/panic unwind after
/// `to_erl` changes it. OTP uses a deliberately noncanonical mode rather than
/// `cfmakeraw`: breaks and parity errors remain classified, output processing
/// and tab expansion stay enabled, and reads use `VMIN=0`/`VTIME=0`.
struct TerminalModeGuard {
    terminal: OwnedFd,
    saved: rustix::termios::Termios,
}

impl TerminalModeGuard {
    fn install(terminal: impl AsFd) -> Result<Option<Self>, String> {
        use rustix::termios::{
            InputModes, LocalModes, OptionalActions, OutputModes, SpecialCodeIndex, tcgetattr,
            tcsetattr,
        };

        // OTP to_erl.c ignores a failed `tcgetattr` and continues without a
        // terminal mode, so every query failure selects the unguarded path.
        let saved = match tcgetattr(terminal.as_fd()) {
            Ok(saved) => saved,
            Err(_) => return Ok(None),
        };
        let owned = rustix::io::dup(terminal.as_fd())
            .map_err(|error| format!("cannot retain terminal for restoration: {error}"))?;
        let mut attached = saved.clone();
        attached.input_modes = InputModes::BRKINT | InputModes::IGNPAR;
        attached.output_modes = OutputModes::OPOST;
        #[cfg(any(target_os = "android", target_os = "linux"))]
        attached.output_modes.insert(OutputModes::XTABS);
        attached.local_modes = LocalModes::empty();
        attached.special_codes[SpecialCodeIndex::VMIN] = 0;
        attached.special_codes[SpecialCodeIndex::VTIME] = 0;
        attached.special_codes[SpecialCodeIndex::VINTR] = 3;
        tcsetattr(&owned, OptionalActions::Drain, &attached)
            .map_err(|error| format!("cannot set OTP to_erl terminal mode: {error}"))?;
        Ok(Some(Self {
            terminal: owned,
            saved,
        }))
    }
}

impl Drop for TerminalModeGuard {
    fn drop(&mut self) {
        // Best effort, as OTP to_erl.c restores the saved mode on exit without
        // checking the result.
        let _ = rustix::termios::tcsetattr(
            &self.terminal,
            rustix::termios::OptionalActions::Drain,
            &self.saved,
        );
    }
}

fn write_fd_all(fd: impl AsFd, mut bytes: &[u8]) -> Result<(), String> {
    while !bytes.is_empty() {
        match rustix::io::write(fd.as_fd(), bytes) {
            Ok(0) => return Err("pipe write made no progress".to_owned()),
            Ok(count) => bytes = &bytes[count..],
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(format!("pipe write failed: {error}")),
        }
    }
    Ok(())
}

fn launch_error(tool: &str, detail: String) -> ExitCode {
    if tool == "run_erl" {
        // run_erl.c:381 prints the "already running" refusal bare, on stderr,
        // without the error_logf prefix every other diagnostic carries. It is
        // produced in exactly one place, `create_named_pipe_pair`.
        if detail.starts_with("Erlang already running on pipe ") {
            eprintln!("{detail}");
        } else {
            eprintln!("{}\n{detail}", error_log_prefix());
        }
        return ExitCode::FAILURE;
    }
    eprintln!("dreamvm: {tool}: --pipe-to: {detail}");
    ExitCode::from(EXIT_USAGE)
}

/// Run the private supervisor or PTY-session helper when `program` names one.
/// `args` are the arguments after the program name.
pub(super) fn run_reserved_program(program: &str, args: &[String]) -> Option<ExitCode> {
    match program {
        PTY_EXEC_PROGRAM => Some(run_ctty_exec(args)),
        SUPERVISOR_PROGRAM => Some(match InternalArgs::parse(args) {
            Ok(args) => run_supervisor(args),
            Err(message) => {
                eprintln!("dreamvm internal pipe supervisor: {message}");
                ExitCode::from(EXIT_USAGE)
            }
        }),
        _ => None,
    }
}

/// Safe controlling-terminal trampoline invoked inside the spawned child process
/// before `exec`ing the target VM or `/bin/sh`: creates a new session, opens the
/// PTY slave without `O_NOCTTY` (acquiring it as this session's controlling
/// terminal per POSIX), duplicates it onto stdin/stdout/stderr, and `exec`s the
/// target command without requiring `unsafe` `pre_exec`.
fn run_ctty_exec(args: &[String]) -> ExitCode {
    if args.len() < 3 || args.get(2).map(String::as_str) != Some("--") {
        eprintln!("dreamvm internal pty exec: malformed invocation");
        return ExitCode::from(EXIT_USAGE);
    }
    let slave_path = &args[0];
    let tool = &args[1];
    let child_args = &args[3..];

    if let Err(error) = setsid() {
        eprintln!("dreamvm internal pty exec: setsid failed: {error}");
        return ExitCode::FAILURE;
    }
    let tty = match open(slave_path.as_str(), OFlags::RDWR, Mode::empty()) {
        Ok(fd) => fd,
        Err(error) => {
            eprintln!("dreamvm internal pty exec: cannot open PTY slave {slave_path}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let _ = rustix::process::ioctl_tiocsctty(&tty);
    if let Err(error) = rustix::stdio::dup2_stdin(&tty)
        .and_then(|()| rustix::stdio::dup2_stdout(&tty))
        .and_then(|()| rustix::stdio::dup2_stderr(&tty))
    {
        eprintln!("dreamvm internal pty exec: cannot bind stdio to PTY: {error}");
        return ExitCode::FAILURE;
    }
    drop(tty);

    let mut command = if tool == "run_erl" {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").args(child_args);
        command
    } else {
        let executable = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(error) => {
                eprintln!("dreamvm internal pty exec: cannot locate executable: {error}");
                return ExitCode::FAILURE;
            }
        };
        let mut command = Command::new(executable);
        command.arg0(tool).args(child_args);
        command
    };

    let err = command.exec();
    eprintln!("dreamvm internal pty exec: exec failed for {tool}: {err}");
    ExitCode::FAILURE
}

struct InternalArgs {
    tool: String,
    target: PipeTarget,
    log_dir: PathBuf,
    ready_path: PathBuf,
    mode: LaunchMode,
    child_args: Vec<String>,
}

impl InternalArgs {
    fn parse(args: &[String]) -> Result<Self, &'static str> {
        if args.len() < 7 || args.get(6).map(String::as_str) != Some("--") {
            return Err("malformed private invocation");
        }
        let tool = args[0].clone();
        if !matches!(tool.as_str(), "elixir" | "elixirc" | "iex" | "run_erl") {
            return Err("unknown detached tool");
        }
        let path = PathBuf::from(&args[2]);
        let target = match args[1].as_str() {
            "dir" => PipeTarget::Directory(path),
            "pipe" => PipeTarget::Named(path),
            _ => return Err("unknown pipe target mode"),
        };
        let mode = match args[5].as_str() {
            "daemon" => LaunchMode::Daemon,
            "foreground" => LaunchMode::Foreground,
            _ => return Err("unknown launch mode"),
        };
        if tool == "run_erl" && args.len() < 8 {
            return Err("malformed run_erl command invocation");
        }
        Ok(Self {
            tool,
            target,
            log_dir: PathBuf::from(&args[3]),
            ready_path: PathBuf::from(&args[4]),
            mode,
            child_args: args[7..].to_vec(),
        })
    }
}

fn run_supervisor(args: InternalArgs) -> ExitCode {
    // A foreground run stays in the caller's process group, so the terminal's
    // job-control signals reach the supervisor as they reach `run_erl`.
    if args.mode.detaches_session()
        && let Err(error) = setsid()
    {
        let _ = report_ready(
            &args.ready_path,
            Err(format!("cannot detach session: {error}")),
        );
        return ExitCode::FAILURE;
    }

    // From here a stop request is a flag the startup steps and the work loop
    // consult, so a supervisor told to stop unwinds and retires what it made
    // instead of dying with its FIFO pair in place.
    let shutdown = Arc::new(AtomicBool::new(false));
    for signal in [SIGTERM, SIGINT] {
        if let Err(error) = signal_hook::flag::register(signal, Arc::clone(&shutdown)) {
            let _ = report_ready(
                &args.ready_path,
                Err(format!("cannot install signal handlers: {error}")),
            );
            return ExitCode::FAILURE;
        }
    }

    let mut supervisor = match Supervisor::start(&args, &shutdown) {
        Ok(supervisor) => supervisor,
        Err(error) => {
            let _ = report_ready(&args.ready_path, Err(error));
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = report_ready(&args.ready_path, Ok(())) {
        // Dropping the supervisor stops and reaps the VM.
        let _ = writeln!(supervisor.status_log, "readiness report failed: {error}");
        return ExitCode::FAILURE;
    }

    match supervisor.drive(&shutdown) {
        Ok(SupervisorOutcome::PtyEof) => ExitCode::SUCCESS,
        Ok(SupervisorOutcome::VmClosed) => {
            // run_erl.c:659-665. In `-daemon` mode this stderr is /dev/null,
            // exactly as run_erl's is after `daemon_init`; a foreground
            // run_erl shows it and exits 1.
            eprintln!("{}\nErlang closed the connection.", error_log_prefix());
            ExitCode::FAILURE
        }
        Err(error) => {
            let _ = writeln!(supervisor.status_log, "supervisor failed: {error}");
            eprintln!("{}\n{error}", error_log_prefix());
            ExitCode::FAILURE
        }
    }
}

/// How the supervisor's work loop ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SupervisorOutcome {
    /// The PTY master reached end-of-file; run_erl exits 0 (run_erl.c:667).
    PtyEof,
    /// The supervised VM is gone. On Linux the PTY master reports `EIO` once
    /// the last slave descriptor closes, which run_erl reports as
    /// `Erlang closed the connection.` before exiting 1 (run_erl.c:659-665).
    VmClosed,
}

/// run_erl's non-daemon diagnostic prefix (run_erl.c::error_logf).
///
/// DREAM omits the `__LINE__` field, which names a line in `run_erl.c` and has
/// no counterpart here. The program name, pid, and `ctime` stamp are the parts
/// an operator reads, and they are reproduced.
fn error_log_prefix() -> String {
    let stamp = strftime_via_date("%a %b %e %T %Y", false).unwrap_or_default();
    format!("run_erl [{}] {stamp}", std::process::id())
}

/// Format the current time with `strftime`-style `format` by running
/// `date(1)`, which keeps libc's time formatting without an `unsafe` binding.
/// `gmt` renders `gmtime()`'s zero-offset `GMT` zone. `None` when `date`
/// cannot run, fails, or renders more than run_erl's `ALIVE_BUFFSIZ` buffer
/// holds: a format can request an arbitrarily wide field, so at most one byte
/// past the buffer is read before `date` is killed and reaped.
pub(crate) fn strftime_via_date(format: &str, gmt: bool) -> Option<String> {
    // The buffer plus the newline `date` appends, plus one byte to tell
    // "exactly full" from "overflowed".
    const READ_LIMIT: u64 = ALIVE_BUFFSIZ as u64 + 1;
    let mut command = Command::new("date");
    if gmt {
        command.env("TZ", "GMT0");
    }
    let mut child = command
        .arg(format!("+{format}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let read = match child.stdout.take() {
        Some(stdout) => stdout.take(READ_LIMIT).read_to_end(&mut bytes),
        None => Err(std::io::ErrorKind::BrokenPipe.into()),
    };
    if read.is_err() || bytes.len() as u64 >= READ_LIMIT {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    if !child.wait().ok()?.success() {
        return None;
    }
    // `date` appends one newline that strftime does not; any line break the
    // format itself produces is part of the timestamp.
    let text = String::from_utf8_lossy(&bytes);
    Some(text.strip_suffix('\n').unwrap_or(&text).to_owned())
}

fn report_ready(path: &Path, status: Result<(), String>) -> Result<(), String> {
    let mut stream = std::os::unix::net::UnixStream::connect(path)
        .map_err(|error| format!("cannot connect to {}: {error}", path.display()))?;
    match status {
        Ok(()) => stream
            .write_all(b"ok\n")
            .map_err(|error| format!("cannot send ready status: {error}")),
        Err(message) => writeln!(stream, "error\n{message}")
            .map_err(|error| format!("cannot send startup error: {error}")),
    }
}

#[derive(Debug, Eq, PartialEq)]
enum ControlEvent {
    Attach,
    Frame(Vec<u8>),
    Overflow,
}

/// What one FIFO read yields: its control events in order, and the plain bytes
/// left once frames are stripped. run_erl.c:742-746 strips the frames from the
/// whole read before classifying what remains, so the plain bytes stay one
/// extent.
#[derive(Debug, Default, Eq, PartialEq)]
struct ControlRead {
    events: Vec<ControlEvent>,
    plain: Vec<u8>,
}

/// Incremental parser for the small application-program-command stream used
/// by `to_erl`. An unterminated frame is retained across FIFO reads, and no
/// frame, complete or not, may exceed [`MAX_CONTROL_FRAME`] bytes. After an
/// overflow, bytes are discarded until a fresh attach handshake arrives so
/// attacker-controlled residue cannot reach the PTY as shell input.
struct PipeControl {
    pending: Vec<u8>,
    require_handshake: bool,
}

impl PipeControl {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
            require_handshake: false,
        }
    }

    fn detach(&mut self) {
        self.pending.clear();
        self.require_handshake = true;
    }

    fn push(&mut self, bytes: &[u8]) -> ControlRead {
        self.pending.extend_from_slice(bytes);
        let mut read = ControlRead::default();

        if self.require_handshake {
            let attach = self
                .pending
                .windows(2)
                .position(|window| window == b"\x1bl");
            let Some(attach) = attach else {
                let split_escape = self.pending.last() == Some(&0x1b);
                self.pending.clear();
                if split_escape {
                    self.pending.push(0x1b);
                }
                return read;
            };
            self.pending.drain(..attach);
            self.require_handshake = false;
        }

        loop {
            if self.pending.starts_with(b"\x1bl") {
                self.pending.drain(..2);
                read.events.push(ControlEvent::Attach);
                continue;
            }

            if self.pending.starts_with(b"\x1b_") {
                let end = self
                    .pending
                    .windows(2)
                    .position(|window| window == b"\x1b\\");
                if let Some(end) = end
                    && end + 2 <= MAX_CONTROL_FRAME
                {
                    let payload = self.pending[2..end].to_vec();
                    self.pending.drain(..end + 2);
                    read.events.push(ControlEvent::Frame(payload));
                    continue;
                }
                if end.is_some() || self.pending.len() > MAX_CONTROL_FRAME {
                    self.detach();
                    read.events.push(ControlEvent::Overflow);
                }
                return read;
            }

            if self.pending.is_empty() || self.pending == b"\x1b" {
                return read;
            }
            let stop = self
                .pending
                .iter()
                .position(|byte| *byte == 0x1b)
                .unwrap_or(self.pending.len());
            read.plain.extend(self.pending.drain(..stop.max(1)));
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LogConfig {
    generations: usize,
    max_size: usize,
}

impl LogConfig {
    fn from_env() -> Result<Self, String> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Result<Self, String> {
        let generations = parse_log_setting(
            "RUN_ERL_LOG_GENERATIONS",
            lookup("RUN_ERL_LOG_GENERATIONS"),
            DEFAULT_LOG_GENERATIONS,
            MIN_LOG_GENERATIONS,
            MAX_LOG_GENERATIONS,
        )?;
        let max_size = parse_log_setting(
            "RUN_ERL_LOG_MAXSIZE",
            lookup("RUN_ERL_LOG_MAXSIZE"),
            DEFAULT_LOG_MAX_SIZE,
            MIN_LOG_MAX_SIZE,
            MAX_LOG_MAX_SIZE,
        )?;
        Ok(Self {
            generations,
            max_size,
        })
    }
}

fn parse_log_setting(
    name: &str,
    value: Option<String>,
    default: usize,
    minimum: usize,
    maximum: usize,
) -> Result<usize, String> {
    let Some(value) = value else {
        return Ok(default);
    };
    let parsed = value.parse::<usize>().map_err(|_| {
        format!("{name} must be an integer between {minimum} and {maximum}, got {value:?}")
    })?;
    if !(minimum..=maximum).contains(&parsed) {
        return Err(format!(
            "{name} must be between {minimum} and {maximum}, got {parsed}"
        ));
    }
    Ok(parsed)
}

/// Timestamping controls for the rotating log, mirroring run_erl's
/// `RUN_ERL_LOG_ALIVE_*` environment surface (run_erl.c:283-311).
#[derive(Clone, Debug, Eq, PartialEq)]
struct HeartbeatConfig {
    alive: Duration,
    activity: Duration,
    format: String,
    in_utc: bool,
}

impl HeartbeatConfig {
    fn from_env() -> Result<Self, String> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Result<Self, String> {
        // run_erl.c:283-292: RUN_ERL_LOG_ALIVE_MINUTES sets the alive period and
        // derives the activity threshold as alive/3 (bumped to 1 when that
        // truncates to 0), unless RUN_ERL_LOG_ACTIVITY_MINUTES overrides it.
        let mut alive_minutes = DEFAULT_LOG_ALIVE_MINUTES;
        let mut activity_minutes = DEFAULT_LOG_ACTIVITY_MINUTES;
        if let Some(value) = lookup("RUN_ERL_LOG_ALIVE_MINUTES") {
            alive_minutes = parse_alive_minutes("RUN_ERL_LOG_ALIVE_MINUTES", &value)?;
            activity_minutes = (alive_minutes / 3).max(1);
        }
        if let Some(value) = lookup("RUN_ERL_LOG_ACTIVITY_MINUTES") {
            activity_minutes = parse_alive_minutes("RUN_ERL_LOG_ACTIVITY_MINUTES", &value)?;
        }
        // run_erl.c:301-309: a custom strftime format, capped at ALIVE_BUFFSIZ.
        let format = match lookup("RUN_ERL_LOG_ALIVE_FORMAT") {
            Some(format) => {
                // A byte bound like OTP's `strlen`; the diagnostic is OTP's text.
                if format.len() > MAX_LOG_ALIVE_FORMAT {
                    return Err(format!(
                        "RUN_ERL_LOG_ALIVE_FORMAT can contain a maximum of \
                         {MAX_LOG_ALIVE_FORMAT} characters"
                    ));
                }
                format
            }
            None => DEFAULT_LOG_ALIVE_FORMAT.to_string(),
        };
        // run_erl.c:310-312: set and not "0" selects gmtime over localtime.
        let in_utc = lookup("RUN_ERL_LOG_ALIVE_IN_UTC").is_some_and(|value| value != "0");
        Ok(Self {
            alive: Duration::from_secs(alive_minutes * 60),
            activity: Duration::from_secs(activity_minutes * 60),
            format,
            in_utc,
        })
    }
}

// run_erl uses atoi and rejects only 0 with "Minimum value ... is 1". DREAM
// keeps the stricter integer parse the sibling log settings already use, so a
// malformed value fails loudly at the launcher boundary before the VM starts
// instead of silently degrading (a negative atoi would give run_erl a negative
// select timeout).
//
// run_erl multiplies the minutes by 60 in a C `int`, so the largest value it can
// represent is `i32::MAX / 60`. Larger values are refused here too, which also
// keeps the conversion to seconds from overflowing.
fn parse_alive_minutes(name: &str, value: &str) -> Result<u64, String> {
    let parsed = value.parse::<u64>().map_err(|_| {
        format!("{name} must be a positive integer number of minutes, got {value:?}")
    })?;
    if parsed < 1 {
        return Err(format!(
            "Minimum value for {name} is 1 (current value is {value})"
        ));
    }
    if parsed > MAX_LOG_ALIVE_MINUTES {
        return Err(format!(
            "Maximum value for {name} is {MAX_LOG_ALIVE_MINUTES} (current value is {value})"
        ));
    }
    Ok(parsed)
}

/// Render `now` with the alive-format string exactly as run_erl does. The CLI
/// is `#![forbid(unsafe_code)]`, so it cannot call libc `strftime`/`localtime`
/// directly; the POSIX `date` utility performs the identical libc call (honoring
/// `%Z` timezone abbreviations that no pure-Rust formatter reproduces). This
/// mirrors the launcher's existing "shell the POSIX tool rather than open an
/// unsafe libc exception" pattern.
///
/// run_erl's UTC branch calls `gmtime()`, whose `%Z` is glibc's hard-coded
/// `GMT` -- not the `UTC` that coreutils `date -u` prints. `TZ=GMT0` reproduces
/// `gmtime`'s zero-offset `GMT` zone exactly, so the timestamp matches run_erl
/// on the same host. The local branch is plain `localtime()`, which `date`
/// already renders identically under the inherited `TZ`.
fn format_alive_timestamp(config: &HeartbeatConfig) -> String {
    alive_text(strftime_via_date(&config.format, config.in_utc))
}

/// run_erl renders into an `ALIVE_BUFFSIZ`-byte buffer with `strftime`, which
/// reports failure -- and run_erl then prints the fallback text -- when the
/// result and its terminator do not fit, and also when the result is empty
/// (run_erl.c:604-609).
fn alive_text(rendered: Option<String>) -> String {
    match rendered {
        Some(text) if !text.is_empty() && text.len() < ALIVE_BUFFSIZ => text,
        _ => ALIVE_FORMAT_FALLBACK.to_string(),
    }
}

struct RotatingLog {
    dir: PathBuf,
    config: LogConfig,
    heartbeat: HeartbeatConfig,
    generation: usize,
    size: usize,
    file: File,
}

impl RotatingLog {
    fn open(dir: &Path, config: LogConfig, heartbeat: HeartbeatConfig) -> Result<Self, String> {
        let generation = find_current_log_generation(dir, config.generations)?;
        let (file, size) =
            open_log_generation(dir, config.generations, generation, true, &heartbeat)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            config,
            heartbeat,
            generation,
            size,
            file,
        })
    }

    fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.size.saturating_add(bytes.len()) > self.config.max_size {
            self.generation = next_generation(self.generation, self.config.generations);
            (self.file, self.size) = open_log_generation(
                &self.dir,
                self.config.generations,
                self.generation,
                false,
                &self.heartbeat,
            )?;
        }
        self.file
            .write_all(bytes)
            .and_then(|()| self.file.flush())
            .map_err(|error| format!("cannot write detached VM log: {error}"))?;
        self.size = self.size.saturating_add(bytes.len());
        Ok(())
    }
}

fn find_current_log_generation(dir: &Path, generations: usize) -> Result<usize, String> {
    let mut exists = vec![false; generations + 1];
    for entry in std::fs::read_dir(dir)
        .map_err(|error| format!("cannot inspect log directory {}: {error}", dir.display()))?
    {
        let entry = entry
            .map_err(|error| format!("cannot inspect log directory {}: {error}", dir.display()))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(number) = name.strip_prefix("erlang.log.") else {
            continue;
        };
        if let Ok(number) = number.parse::<usize>()
            && (1..=generations).contains(&number)
        {
            exists[number] = true;
        }
    }

    // Match run_erl's hole convention: the file before the first hole after a
    // contiguous run is current. The zero sentinel makes an empty directory
    // start at generation 1.
    let mut next = 0;
    for number in (0..=generations).rev() {
        let present = number != 0 && exists[number];
        if present {
            if next != 0 {
                break;
            }
        } else {
            next = number;
        }
    }
    Ok(if next == 0 {
        1
    } else {
        previous_generation(next, generations)
    })
}

fn open_log_generation(
    dir: &Path,
    generations: usize,
    generation: usize,
    append: bool,
    heartbeat: &HeartbeatConfig,
) -> Result<(File, usize), String> {
    let hole = dir.join(format!(
        "erlang.log.{}",
        next_generation(generation, generations)
    ));
    let _ = std::fs::remove_file(hole);

    let path = dir.join(format!("erlang.log.{generation}"));
    let (mut file, length) = open_regular_log(&path, append)?;
    let mut size = if append {
        length.try_into().unwrap_or(usize::MAX)
    } else {
        0
    };
    // run_erl.c:870-885 timestamps this banner with the alive format, in every
    // generation, and counts it toward the log size.
    let header = format!(
        "\n=====\n===== LOGGING STARTED {}\n=====\n",
        format_alive_timestamp(heartbeat)
    );
    file.write_all(header.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|error| format!("cannot initialize {}: {error}", path.display()))?;
    size = size.saturating_add(header.len());
    Ok((file, size))
}

fn next_generation(current: usize, generations: usize) -> usize {
    if current >= generations {
        1
    } else {
        current + 1
    }
}

/// Allocate the supervisor's PTY as `(master, slave)`. Both descriptors are
/// close-on-exec: the VM receives the slave only as its duplicated standard
/// streams, as run_erl's child closes its master and source slave
/// (run_erl.c:408-421,458).
fn open_pty() -> Result<(OwnedFd, OwnedFd, std::ffi::CString), String> {
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)
        .map_err(|error| format!("cannot allocate PTY: {error}"))?;
    rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC)
        .map_err(|error| format!("cannot configure PTY: {error}"))?;
    grantpt(&master).map_err(|error| format!("cannot grant PTY: {error}"))?;
    unlockpt(&master).map_err(|error| format!("cannot unlock PTY: {error}"))?;
    let slave_name = ptsname(&master, Vec::new())
        .map_err(|error| format!("cannot resolve PTY slave: {error}"))?;
    // Open with `O_NOCTTY` in the supervisor so the child process can call
    // `setsid()` and acquire the slave as its own controlling terminal.
    let slave = open(
        &slave_name,
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| {
        format!(
            "cannot open PTY slave {}: {error}",
            slave_name.to_string_lossy()
        )
    })?;
    Ok((master, slave, slave_name))
}

/// Read what is immediately readable on `fd`, up to `limit` bytes, without
/// blocking.
///
/// The post-exit flush the supervisor owes its log and its attached `to_erl`
/// client. Every read is gated on a zero-timeout `poll`, and the loop ends at
/// `limit`, end-of-file, a read error, or the moment the fd is no longer
/// readable, so the result is a bounded prefix of the pending output.
///
/// The gate is load-bearing, not defensive dressing. The PTY master is a
/// BLOCKING fd (`openpt` is called without `O_NONBLOCK`) and a master reports
/// end-of-file only once the LAST slave fd closes -- so a grandchild that
/// outlived the command, a backgrounded job or a detached daemon, leaves this
/// fd permanently open and permanently empty. An unguarded read there parks the
/// supervisor forever on a VM that has already exited, and neither the log nor
/// an attached client ever learns the VM is gone. Measured on the exact
/// arrangement `Supervisor::start` produces (a `/bin/sh -c` child holding the
/// slave as its stdio, the parent keeping no slave copy): `sh -c 'echo hi'`
/// fails the read with `EIO` in under a millisecond, while
/// `sh -c 'sleep 20 & exit 0'` never returns at all. `setsid ... &` and a
/// backgrounded subshell behave the same.
///
/// `run_erl.c:586-590` reaches the same bound from the other side: when its
/// `waitpid(..., WNOHANG)` reports the child gone it arms `alarm(5)` and clears
/// the `select` fd sets, so the exit starts a hard grace window and every later
/// read still goes through `select`. OTP never issues an unguarded read on the
/// master either.
fn read_pending(fd: &OwnedFd, limit: usize) -> Result<Vec<u8>, String> {
    let mut buffer = [0_u8; 8192];
    let mut pending = Vec::new();
    // A grandchild that is still writing can keep the fd readable indefinitely.
    // This is a courtesy flush of what the exited VM left behind, not a
    // transfer, so cap it the way the client backlog is capped; OTP bounds the
    // same window with `alarm(5)`.
    while pending.len() < limit {
        let mut poll_fds = [PollFd::new(fd, PollFlags::IN)];
        match poll(&mut poll_fds, Some(&POLL_NOW)) {
            Ok(0) => break,
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(format!("PTY drain poll failed: {error}")),
        }
        if !poll_fds[0].revents().contains(PollFlags::IN) {
            break;
        }
        let room = buffer.len().min(limit - pending.len());
        match rustix::io::read(fd, &mut buffer[..room]) {
            Ok(0) => break,
            Ok(count) => pending.extend_from_slice(&buffer[..count]),
            Err(rustix::io::Errno::INTR) => continue,
            // `EIO` is the master's own hangup, and every other error ends the
            // flush the same way: the caller reports `VmClosed` regardless.
            Err(_) => break,
        }
    }
    Ok(pending)
}

fn previous_generation(current: usize, generations: usize) -> usize {
    if current <= 1 {
        generations
    } else {
        current - 1
    }
}

struct Supervisor {
    child: Child,
    child_pid: Pid,
    master: OwnedFd,
    output: Option<OwnedFd>,
    pipes: PipePair,
    log: RotatingLog,
    heartbeat: HeartbeatConfig,
    last_io: Instant,
    status_log: File,
    control: PipeControl,
    attached: bool,
    output_pending: Vec<u8>,
    output_offset: usize,
}

impl Supervisor {
    fn start(args: &InternalArgs, shutdown: &AtomicBool) -> Result<Self, String> {
        // Validate the logging configuration before touching the filesystem or
        // acquiring a controlling terminal. A refused setting leaves no
        // directories behind, and an early PTY close cannot deliver SIGHUP
        // before the supervisor reports the useful diagnostic. A bad
        // RUN_ERL_LOG_ALIVE_* value must also fail before the VM starts.
        let heartbeat = HeartbeatConfig::from_env()?;
        let log_config = LogConfig::from_env()?;

        let pipe_parent = match &args.target {
            PipeTarget::Directory(dir) => Some(dir.as_path()),
            PipeTarget::Named(base) => base
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty()),
        };
        if let Some(parent) = pipe_parent {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        std::fs::create_dir_all(&args.log_dir)
            .map_err(|error| format!("cannot create {}: {error}", args.log_dir.display()))?;

        // The FIFO pair comes before the log is opened, matching run_erl's
        // order (create the FIFOs in `main`, open the log inside `pass_on`).
        // A run refused because another run_erl already owns the pipe must not
        // leave a `LOGGING STARTED` banner behind.
        let (read, write) = create_pipe_pair(&args.target)?;
        let pipes = PipePair::open(read, write)?;
        if let Some(launcher_dir) = args.ready_path.parent() {
            pipes.record_for_launcher(launcher_dir);
        }
        // A stop request that arrived during startup ends it here, with the
        // pair dropped (and so retired) on the way out.
        let stopped = || {
            shutdown
                .load(Ordering::Acquire)
                .then(|| "startup was cancelled".to_owned())
        };
        if let Some(cancelled) = stopped() {
            return Err(cancelled);
        }
        let log = RotatingLog::open(&args.log_dir, log_config, heartbeat.clone())?;
        if let Some(cancelled) = stopped() {
            return Err(cancelled);
        }

        let (master, slave, slave_name) = open_pty()?;

        // run_erl.c:1096-1113: RUN_ERL_DISABLE_FLOWCNTRL (set to anything) clears
        // XON/XOFF flow control on the child's terminal, so Ctrl-S / Ctrl-Q reach
        // the application instead of pausing the tty.
        if std::env::var_os("RUN_ERL_DISABLE_FLOWCNTRL").is_some() {
            disable_flow_control(&slave)?;
        }

        let status_path = args.log_dir.join("run_erl.log");
        let mut status_log = append_log(&status_path)?;
        writeln!(
            status_log,
            "dreamvm pipe supervisor [{}]",
            std::process::id()
        )
        .map_err(|error| format!("cannot initialize {}: {error}", status_path.display()))?;

        let executable = std::env::current_exe()
            .map_err(|error| format!("cannot locate this executable: {error}"))?;
        let slave_path_str = slave_name
            .to_str()
            .map_err(|_| "PTY slave path is not valid UTF-8".to_string())?;
        let mut command = Command::new(executable);
        command
            .arg0(PTY_EXEC_PROGRAM)
            .arg(slave_path_str)
            .arg(&args.tool)
            .arg("--")
            .args(&args.child_args)
            .stdin(Stdio::from(slave.try_clone().map_err(|error| {
                format!("cannot duplicate PTY stdin: {error}")
            })?))
            .stdout(Stdio::from(slave.try_clone().map_err(|error| {
                format!("cannot duplicate PTY stdout: {error}")
            })?))
            .stderr(Stdio::from(slave));
        let child = command
            .spawn()
            .map_err(|error| format!("cannot start detached {} VM: {error}", args.tool))?;
        let Some(child_pid) = Pid::from_raw(child.id() as i32) else {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return Err("detached VM has an invalid pid".to_string());
        };

        Ok(Self {
            child,
            child_pid,
            master,
            output: None,
            pipes,
            log,
            heartbeat,
            last_io: Instant::now(),
            status_log,
            control: PipeControl::new(),
            attached: false,
            output_pending: Vec::new(),
            output_offset: 0,
        })
    }

    fn drive(&mut self, shutdown: &AtomicBool) -> Result<SupervisorOutcome, String> {
        let mut buffer = [0_u8; 8192];
        let outcome = loop {
            self.flush_output();

            if shutdown.load(Ordering::Acquire) {
                let _ = writeln!(
                    self.status_log,
                    "signal received -- forwarding SIGTERM to child [{}]",
                    self.child_pid.as_raw_nonzero()
                );
                let _ = kill_process_group(self.child_pid, Signal::TERM);
                let _ = kill_process(self.child_pid, Signal::TERM);
                let grace_deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < grace_deadline {
                    let pending = read_pending(&self.master, MAX_CLIENT_BACKLOG)?;
                    if !pending.is_empty() {
                        self.forward_output(&pending)?;
                    }
                    if self.child.try_wait().ok().flatten().is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                let pending = read_pending(&self.master, MAX_CLIENT_BACKLOG)?;
                if !pending.is_empty() {
                    self.forward_output(&pending)?;
                }
                if self.child.try_wait().ok().flatten().is_none() {
                    let _ = kill_process_group(self.child_pid, Signal::KILL);
                    let _ = self.child.kill();
                }
                break SupervisorOutcome::PtyEof;
            }

            let (master_ready, input_ready) = {
                let mut fds = [
                    PollFd::new(
                        &self.master,
                        PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
                    ),
                    PollFd::new(
                        &self.pipes.input,
                        PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
                    ),
                ];
                match poll(&mut fds, Some(&POLL_INTERVAL)) {
                    Ok(_) => {}
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(format!("pipe poll failed: {error}")),
                }
                (fds[0].revents(), fds[1].revents())
            };

            // run_erl.c:592-614: stamp the log before the traffic it explains.
            // A fully idle alive-period writes an `ALIVE` line; readable traffic
            // after an idle stretch longer than the activity threshold writes a
            // plain timestamp. Both go to the log only, never to the client.
            let data_ready =
                master_ready.contains(PollFlags::IN) || input_ready.contains(PollFlags::IN);
            let now = Instant::now();
            if data_ready {
                if now.duration_since(self.last_io) > self.heartbeat.activity {
                    self.write_heartbeat(false)?;
                }
                self.last_io = now;
            } else if now.duration_since(self.last_io) >= self.heartbeat.alive {
                self.write_heartbeat(true)?;
                self.last_io = now;
            }

            if master_ready.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR) {
                match rustix::io::read(&self.master, &mut buffer) {
                    Ok(0) => break SupervisorOutcome::PtyEof,
                    Ok(count) => self.forward_output(&buffer[..count])?,
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                    Err(rustix::io::Errno::IO) if master_ready.contains(PollFlags::HUP) => {
                        break SupervisorOutcome::VmClosed;
                    }
                    Err(error) => return Err(format!("PTY read failed: {error}")),
                }
            }

            if input_ready.contains(PollFlags::IN) {
                match rustix::io::read(&self.pipes.input, &mut buffer) {
                    Ok(0) => {}
                    Ok(count) => self.accept_input(&buffer[..count])?,
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(format!("pipe read failed: {error}")),
                }
            }

            if self
                .child
                .try_wait()
                .map_err(|error| format!("cannot inspect detached VM: {error}"))?
                .is_some()
            {
                // Flush what the VM left behind before removing the FIFO pair.
                let pending = read_pending(&self.master, MAX_CLIENT_BACKLOG)?;
                if !pending.is_empty() {
                    self.forward_output(&pending)?;
                }
                // The VM is gone, which is the same condition run_erl reaches
                // through the PTY master's `EIO`.
                break SupervisorOutcome::VmClosed;
            }
        };
        let _ = self.child.wait();
        self.settle_client_output();
        Ok(outcome)
    }

    /// Give an attached client a bounded window to take output still queued
    /// for it once the VM is gone, then record anything it never read.
    fn settle_client_output(&mut self) {
        let deadline = Instant::now() + FINAL_FLUSH_TIMEOUT;
        self.flush_output();
        while let Some(output) = self.output.as_ref()
            && !self.output_pending.is_empty()
        {
            if Instant::now() >= deadline {
                let _ = writeln!(
                    self.status_log,
                    "pipe client left {} bytes of output unread after the VM exited",
                    self.output_pending.len() - self.output_offset
                );
                return;
            }
            let mut fds = [PollFd::new(output, PollFlags::OUT)];
            match poll(&mut fds, Some(&POLL_INTERVAL)) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(_) => return,
            }
            self.flush_output();
        }
    }

    /// Write run_erl's `ALIVE`/activity timestamp line to the rotating log.
    /// `alive` selects the `ALIVE ` prefix (run_erl.c:611); an activity marker
    /// omits it.
    fn write_heartbeat(&mut self, alive: bool) -> Result<(), String> {
        let prefix = if alive { "ALIVE " } else { "" };
        let line = format!(
            "\n===== {prefix}{}\n",
            format_alive_timestamp(&self.heartbeat)
        );
        self.log.write_chunk(line.as_bytes())
    }

    fn forward_output(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.log.write_chunk(bytes)?;
        if self.attached {
            let unread = self.output_pending.len() - self.output_offset + bytes.len();
            if unread > MAX_CLIENT_BACKLOG {
                let _ = writeln!(
                    self.status_log,
                    "detaching pipe client after {unread} bytes of unread output"
                );
                self.detach_client();
            } else {
                self.output_pending.drain(..self.output_offset);
                self.output_offset = 0;
                self.output_pending.extend_from_slice(bytes);
                self.flush_output();
            }
        }
        Ok(())
    }

    fn flush_output(&mut self) {
        while self.output_offset < self.output_pending.len() {
            let Some(output) = self.output.as_ref() else {
                return;
            };
            match rustix::io::write(output, &self.output_pending[self.output_offset..]) {
                Ok(0) => {
                    self.detach_client();
                    return;
                }
                Ok(count) => self.output_offset += count,
                Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => return,
                Err(_) => {
                    self.detach_client();
                    return;
                }
            }
        }
        self.output_pending.clear();
        self.output_offset = 0;
    }

    fn detach_client(&mut self) {
        self.output = None;
        self.attached = false;
        self.output_pending.clear();
        self.output_offset = 0;
        self.control.detach();
    }

    fn accept_input(&mut self, bytes: &[u8]) -> Result<(), String> {
        let read = self.control.push(bytes);
        for event in read.events {
            match event {
                // A refused attach discards that client's whole read, so
                // none of it reaches the VM.
                ControlEvent::Attach if !self.attach_client() => return Ok(()),
                ControlEvent::Attach => {}
                ControlEvent::Frame(payload) => self.apply_control(&payload),
                ControlEvent::Overflow => {
                    let _ = writeln!(
                        self.status_log,
                        "detaching pipe client: control frame exceeded {MAX_CONTROL_FRAME} bytes"
                    );
                    self.output = None;
                    self.attached = false;
                    self.output_pending.clear();
                    self.output_offset = 0;
                }
            }
        }
        self.forward_input(&read.plain)
    }

    /// Start a client session and report whether it was accepted. A client
    /// that is not reading its output FIFO is refused and logged while the VM
    /// keeps running, as run_erl does (run_erl.c:707-722).
    fn attach_client(&mut self) -> bool {
        if self.output.is_none() {
            match open(
                &self.pipes.read,
                OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(output) => self.output = Some(output),
                Err(error) => {
                    let _ = writeln!(
                        self.status_log,
                        "client expected on FIFO {}, but cannot open it: {error}",
                        self.pipes.read.display()
                    );
                    self.detach_client();
                    return false;
                }
            }
        }
        self.attached = true;
        self.output_pending.clear();
        self.output_offset = 0;
        self.output_pending.extend_from_slice(b"[run_erl v1-0]\n");
        self.flush_output();
        true
    }

    fn apply_control(&self, payload: &[u8]) {
        let Ok(payload) = std::str::from_utf8(payload) else {
            return;
        };
        let Some(value) = payload.strip_prefix("winsize=") else {
            return;
        };
        let Some((columns, rows)) = value.split_once(',') else {
            return;
        };
        let (Ok(ws_col), Ok(ws_row)) = (columns.parse(), rows.parse()) else {
            return;
        };
        if let Err(error) = rustix::termios::tcsetwinsize(
            &self.master,
            rustix::termios::Winsize {
                ws_row,
                ws_col,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        ) {
            // run_erl.c:1437-1439 logs the failure and keeps relaying.
            let _ = writeln!(
                &self.status_log,
                "cannot set window size {ws_col}x{ws_row}: {error}"
            );
        }
    }

    fn forward_input(&mut self, bytes: &[u8]) -> Result<(), String> {
        if is_run_erl_interrupt(bytes) {
            if kill_process_group(self.child_pid, Signal::INT).is_err() {
                let _ = kill_process(self.child_pid, Signal::INT);
            }
        } else if !bytes.is_empty() {
            write_fd_all(&self.master, bytes)?;
        }
        Ok(())
    }
}

fn is_run_erl_interrupt(bytes: &[u8]) -> bool {
    bytes == [0x03]
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        // `ECHILD` means the kernel already reaped the VM (an inherited
        // `SIGCHLD` disposition of `SIG_IGN` does that), so its pid may name
        // another process and must not be signalled. Any other inspection
        // failure still stops and reaps the VM this supervisor owns.
        match self.child.try_wait() {
            Ok(Some(_)) => {}
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::CHILD.raw_os_error()) => {
            }
            Ok(None) | Err(_) => {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
        // Retire the FIFO pair here, where a failure can reach the status log;
        // the `pipes` field then drops after this body and finds nothing left.
        for problem in self.pipes.retire() {
            let _ = writeln!(self.status_log, "cannot retire the pipe pair: {problem}");
        }
    }
}

fn append_log(path: &Path) -> Result<File, String> {
    open_regular_log(path, true).map(|(file, _)| file)
}

/// Open the log at `path` for appending, or truncating when `append` is false,
/// and return it with its length. The open does not block, so a FIFO at the
/// name cannot park the supervisor; only a regular file is a log.
fn open_regular_log(path: &Path, append: bool) -> Result<(File, u64), String> {
    let mut options = OpenOptions::new();
    options
        .create(true)
        .write(true)
        .mode(0o664)
        .custom_flags(OFlags::NONBLOCK.bits() as i32);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    let file = options
        .open(path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "cannot open {}: not a regular file",
            path.display()
        ));
    }
    Ok((file, metadata.len()))
}

/// Create the FIFO pair `to_erl` attaches to, following run_erl.c:358-388.
fn create_pipe_pair(target: &PipeTarget) -> Result<(PathBuf, PathBuf), String> {
    match target {
        PipeTarget::Directory(dir) => create_numbered_pipe_pair(dir),
        PipeTarget::Named(base) => create_named_pipe_pair(base),
    }
}

/// Use an explicit pipe base name verbatim.
///
/// run_erl reuses an existing FIFO (`create_fifo` tolerates `EEXIST`) but
/// refuses to start when the write FIFO already has a reader, which means a
/// live run_erl owns it. That check is the only way an explicit pipe name is
/// protected -- unlike the directory form there is no next number to move to.
fn create_named_pipe_pair(base: &Path) -> Result<(PathBuf, PathBuf), String> {
    let read = PathBuf::from(format!("{}.r", base.display()));
    let write = PathBuf::from(format!("{}.w", base.display()));

    let created_read = create_or_reuse_fifo(&read, "writing")?;
    let created_read_id = if created_read {
        fifo_identity(&read).ok()
    } else {
        None
    };
    let refusal = (|| {
        // Probe only a real FIFO: following another kind of entry could
        // report or adopt a pipe that belongs to someone else.
        if std::fs::symlink_metadata(&write).is_ok() {
            require_fifo_entry(&write, "reading")?;
        }
        if open(
            &write,
            OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .is_ok()
        {
            // run_erl.c:381 -- this exact sentence, on stderr, then exit 1.
            return Err(format!(
                "Erlang already running on pipe {}.",
                base.display()
            ));
        }
        create_or_reuse_fifo(&write, "reading").map(|_| ())
    })();
    if let Err(error) = refusal {
        // Retire only an endpoint this run created; a reused one may belong
        // to the live run_erl that refused us. The created one goes only
        // while it still carries the identity it was created with.
        if let Some(id) = created_read_id {
            let _ = unlink_if_owned(&read, id);
        }
        return Err(error);
    }
    Ok((read, write))
}

/// Create the FIFO at `path`, or reuse an existing one as run_erl's
/// `create_fifo` does. Returns whether this call created it.
fn create_or_reuse_fifo(path: &Path, direction: &str) -> Result<bool, String> {
    match mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::EXIST) => require_fifo_entry(path, direction).map(|()| false),
        Err(error) => Err(format!(
            "Cannot create FIFO {} for {direction}: {error}",
            path.display()
        )),
    }
}

/// Refuse an existing pipe endpoint unless the entry itself is a FIFO. A
/// symlink is refused even when it points at one, since its target may be
/// another session's pipe.
fn require_fifo_entry(path: &Path, direction: &str) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt as _;

    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_fifo() => Ok(()),
        Ok(_) => Err(format!(
            "Cannot create FIFO {} for {direction}: it exists and is not a FIFO",
            path.display()
        )),
        Err(error) => Err(format!(
            "Cannot create FIFO {} for {direction}: {error}",
            path.display()
        )),
    }
}

fn create_numbered_pipe_pair(pipe_dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    let mut highest = 0_u64;
    for entry in std::fs::read_dir(pipe_dir)
        .map_err(|error| format!("cannot inspect {}: {error}", pipe_dir.display()))?
    {
        let entry =
            entry.map_err(|error| format!("cannot inspect {}: {error}", pipe_dir.display()))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(rest) = name.strip_prefix("erlang.pipe.") else {
            continue;
        };
        let Some(number) = rest
            .strip_suffix(".r")
            .or_else(|| rest.strip_suffix(".w"))
            .and_then(|number| number.parse::<u64>().ok())
        else {
            continue;
        };
        highest = highest.max(number);
    }

    let mut number = highest.checked_add(1).ok_or_else(|| {
        format!(
            "cannot allocate a FIFO pair under {}: pipe number overflow",
            pipe_dir.display()
        )
    })?;
    loop {
        let read = pipe_dir.join(format!("erlang.pipe.{number}.r"));
        let write = pipe_dir.join(format!("erlang.pipe.{number}.w"));
        match mkfifoat(CWD, &read, Mode::RUSR | Mode::WUSR) {
            Ok(()) => {}
            Err(rustix::io::Errno::EXIST) => {
                number = number.checked_add(1).ok_or_else(|| {
                    format!(
                        "cannot allocate a FIFO pair under {}: pipe number overflow",
                        pipe_dir.display()
                    )
                })?;
                continue;
            }
            Err(error) => return Err(format!("cannot create {}: {error}", read.display())),
        }
        let read_id = fifo_identity(&read);
        if let Err(error) = mkfifoat(CWD, &write, Mode::RUSR | Mode::WUSR) {
            if let Ok(id) = read_id {
                let _ = unlink_if_owned(&read, id);
            }
            if error == rustix::io::Errno::EXIST {
                number = number.checked_add(1).ok_or_else(|| {
                    format!(
                        "cannot allocate a FIFO pair under {}: pipe number overflow",
                        pipe_dir.display()
                    )
                })?;
                continue;
            }
            return Err(format!("cannot create {}: {error}", write.display()));
        }
        return Ok((read, write));
    }
}

/// The `(device, inode)` of a FIFO endpoint.
type FifoId = (u64, u64);

/// The FIFO endpoints this run created or adopted, with the reader that marks
/// them live. Dropping the pair removes both, whether startup fails or the
/// [`Supervisor`] that owns it retires.
///
/// Each endpoint is remembered by identity (device and inode) as well as by
/// name, so retirement removes the FIFO this run owns and never an entry that
/// replaced it under the same name.
struct PipePair {
    read: PathBuf,
    write: PathBuf,
    read_id: FifoId,
    write_id: FifoId,
    /// The client-to-server FIFO opened read/write, so its read side remains
    /// pollable while no client is attached and a second named run refuses
    /// the pair (`create_named_pipe_pair`). Clients still open the normal
    /// write-only end and retain the OTP `to_erl` contract.
    input: OwnedFd,
}

impl PipePair {
    /// Take ownership of the endpoints just created at `read` and `write`.
    ///
    /// The identities recorded are those of FIFOs at the two names, and the
    /// descriptor opened on `write` must turn out to be the very FIFO recorded
    /// for it. On any failure only an endpoint that still carries its recorded
    /// identity is removed: a name that now belongs to another entry is not
    /// this run's to unlink.
    fn open(read: PathBuf, write: PathBuf) -> Result<Self, String> {
        let read_id = fifo_identity(&read);
        let write_id = fifo_identity(&write);
        let opened = match (&read_id, &write_id) {
            (Ok(_), Ok(write_id)) => open_input(&write, *write_id),
            (Err(message), _) | (_, Err(message)) => Err(message.clone()),
        };
        match (read_id, write_id, opened) {
            (Ok(read_id), Ok(write_id), Ok(input)) => Ok(Self {
                read,
                write,
                read_id,
                write_id,
                input,
            }),
            (read_id, write_id, opened) => {
                let mut message = opened.err().unwrap_or_default();
                for (path, id) in [(&read, read_id), (&write, write_id)] {
                    if let Ok(id) = id
                        && let Err(problem) = unlink_if_owned(path, id)
                    {
                        message.push_str(&format!("; {problem}"));
                    }
                }
                Err(message)
            }
        }
    }

    /// Remove both endpoints this run owns and report what could not be
    /// removed. An endpoint already gone is retired; one replaced by another
    /// entry is left in place.
    fn retire(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for (path, id) in [(&self.read, self.read_id), (&self.write, self.write_id)] {
            match unlink_if_owned(path, id) {
                Ok(Retired::Removed | Retired::Gone) => {}
                Ok(Retired::Replaced) => problems.push(format!(
                    "{} was replaced by another entry; left in place",
                    path.display()
                )),
                Err(message) => problems.push(message),
            }
        }
        problems
    }

    /// Write the endpoints and their identities where the launcher can find
    /// them, so that it can retire the pair if this supervisor is killed
    /// before it can. The record is best effort: the launcher that wants it
    /// reads whatever is there, and a failed write only costs it the cleanup.
    fn record_for_launcher(&self, launcher_dir: &Path) {
        let mut record = Vec::new();
        for (path, (device, inode)) in [(&self.read, self.read_id), (&self.write, self.write_id)] {
            record.extend_from_slice(format!("{device} {inode} ").as_bytes());
            record.extend_from_slice(path.as_os_str().as_bytes());
            record.push(b'\n');
        }
        let _ = std::fs::write(launcher_dir.join(PIPE_RECORD), record);
    }
}

/// The file in the launcher's readiness directory that lists the supervisor's
/// FIFO endpoints.
const PIPE_RECORD: &str = "fifos";

/// What [`unlink_if_owned`] found at an endpoint's name.
#[derive(Debug, Eq, PartialEq)]
enum Retired {
    Removed,
    /// Nothing is at the name any more.
    Gone,
    /// Another entry carries the name; it was not touched.
    Replaced,
}

/// Remove the entry at `path` only if it is the FIFO identified by `id`. The
/// identity is read immediately before the unlink; a name that is gone is not
/// a problem, while any other failure to inspect it is.
fn unlink_if_owned(path: &Path, id: FifoId) -> Result<Retired, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.file_type().is_fifo() && (metadata.dev(), metadata.ino()) == id =>
        {
            match std::fs::remove_file(path) {
                Ok(()) => Ok(Retired::Removed),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Retired::Gone),
                Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
            }
        }
        Ok(_) => Ok(Retired::Replaced),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Retired::Gone),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    }
}

/// Retire the FIFO endpoints a supervisor recorded for its launcher, once it
/// is gone. Endpoints it retired itself are gone already; anything that no
/// longer carries the recorded identity is left alone. Returns the problems
/// that kept an owned endpoint from being removed.
fn retire_recorded_pipes(launcher_dir: &Path) -> Vec<String> {
    let Ok(record) = std::fs::read(launcher_dir.join(PIPE_RECORD)) else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    for line in record.split(|byte| *byte == b'\n') {
        let mut fields = line.splitn(3, |byte| *byte == b' ');
        let (Some(device), Some(inode), Some(path)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let number = |text: &[u8]| std::str::from_utf8(text).ok()?.parse::<u64>().ok();
        let (Some(device), Some(inode)) = (number(device), number(inode)) else {
            continue;
        };
        let path = Path::new(OsStr::from_bytes(path));
        if let Err(problem) = unlink_if_owned(path, (device, inode)) {
            problems.push(format!("cannot retire the pipe pair: {problem}"));
        }
    }
    problems
}

/// The identity of the FIFO at `path`, without following links.
fn fifo_identity(path: &Path) -> Result<FifoId, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    if !metadata.file_type().is_fifo() {
        return Err(format!("{} is not a FIFO", path.display()));
    }
    Ok((metadata.dev(), metadata.ino()))
}

/// Open the client-to-server FIFO read/write and confirm that the descriptor
/// is the FIFO whose identity was recorded for the name.
fn open_input(path: &Path, expected: FifoId) -> Result<OwnedFd, String> {
    let fd = open(
        path,
        OFlags::RDWR | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let file = File::from(fd);
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    if !metadata.file_type().is_fifo() || (metadata.dev(), metadata.ino()) != expected {
        return Err(format!(
            "{} was replaced while it was being opened",
            path.display()
        ));
    }
    Ok(file.into())
}

impl Drop for PipePair {
    /// Unlinks while `input` is still open: the field drops after this body,
    /// so no second named run can see the pair unowned and adopt names that
    /// are about to disappear.
    fn drop(&mut self) {
        for problem in self.retire() {
            eprintln!("dreamvm pipe: {problem}");
        }
    }
}

/// Clear terminal XON/XOFF flow control on `fd`, matching run_erl's
/// RUN_ERL_DISABLE_FLOWCNTRL handling (run_erl.c:1096-1113): drop `IXOFF`, apply
/// immediately, then drop `IXON` and apply again -- two separate `tcsetattr`
/// calls, exactly as run_erl does.
fn disable_flow_control(fd: &OwnedFd) -> Result<(), String> {
    use rustix::termios::{InputModes, OptionalActions, tcgetattr, tcsetattr};

    let mut termios =
        tcgetattr(fd).map_err(|error| format!("cannot read terminal mode: {error}"))?;
    termios.input_modes.remove(InputModes::IXOFF);
    tcsetattr(fd, OptionalActions::Now, &termios)
        .map_err(|error| format!("cannot disable terminal input flow control: {error}"))?;
    termios.input_modes.remove(InputModes::IXON);
    tcsetattr(fd, OptionalActions::Now, &termios)
        .map_err(|error| format!("cannot disable terminal output flow control: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn test_heartbeat(format: &str) -> HeartbeatConfig {
        HeartbeatConfig {
            alive: Duration::from_secs(DEFAULT_LOG_ALIVE_MINUTES * 60),
            activity: Duration::from_secs(DEFAULT_LOG_ACTIVITY_MINUTES * 60),
            format: format.to_string(),
            in_utc: false,
        }
    }

    #[test]
    fn to_erl_classifies_a_leading_switch_before_any_pipe() {
        let parse = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            parse_to_erl_args(&owned).map(|(force, pipe)| (force, pipe.map(str::to_owned)))
        };
        assert_eq!(parse(&[]), Ok((false, None)));
        assert_eq!(parse(&["pipe"]), Ok((false, Some("pipe".to_owned()))));
        assert_eq!(parse(&["-F"]), Ok((true, None)));
        assert_eq!(parse(&["-F", "dir/"]), Ok((true, Some("dir/".to_owned()))));
        // Only the first argument is a switch; the next one names the pipe.
        assert_eq!(parse(&["-F", "-x"]), Ok((true, Some("-x".to_owned()))));
        assert_eq!(parse(&["-h"]), Err(ToErlRefusal::Usage));
        assert_eq!(parse(&["-hx"]), Err(ToErlRefusal::Usage));
        // Anything else that starts with a dash is refused, not treated as a path.
        for unknown in ["-x", "--help", "-", "-/tmp/pipe"] {
            assert_eq!(
                parse(&[unknown, "pipe"]),
                Err(ToErlRefusal::InvalidOption(unknown.to_owned())),
                "{unknown}"
            );
        }
    }

    /// Both usages name the program with `argv[0]` verbatim, including bytes
    /// that are not UTF-8, which `std::env::args` would panic on.
    #[test]
    fn usage_names_the_invocation_path_byte_for_byte() {
        let argv0 = OsStr::from_bytes(b"/opt/\xff/to_erl");
        let text = ToErlRefusal::Usage.text(argv0);
        assert!(text.starts_with(b"Usage: /opt/\xff/to_erl [-h|-F] [pipe_name|pipe_dir/]\n"));
        assert_eq!(
            ToErlRefusal::InvalidOption("-x".to_owned()).text(argv0),
            b"Invalid option '-x'\n"
        );
    }

    #[test]
    fn heartbeat_minutes_beyond_run_erl_int_seconds_are_refused() {
        let lookup = |value: &str| {
            let value = value.to_owned();
            move |name: &str| (name == "RUN_ERL_LOG_ALIVE_MINUTES").then(|| value.clone())
        };
        let config = HeartbeatConfig::from_lookup(lookup(&MAX_LOG_ALIVE_MINUTES.to_string()))
            .expect("the largest representable minutes are accepted");
        assert_eq!(
            config.alive,
            Duration::from_secs(MAX_LOG_ALIVE_MINUTES * 60)
        );
        // Within u64, but `* 60` would overflow a u64 -- and run_erl's int long before.
        for beyond in ["35791395", "18446744073709551615", "307445734561825861"] {
            let error = HeartbeatConfig::from_lookup(lookup(beyond)).expect_err(beyond);
            assert!(
                error.contains("Maximum value for RUN_ERL_LOG_ALIVE_MINUTES"),
                "{error}"
            );
        }
        let activity = |name: &str| {
            (name == "RUN_ERL_LOG_ACTIVITY_MINUTES").then(|| "18446744073709551615".to_owned())
        };
        let error = HeartbeatConfig::from_lookup(activity).expect_err("activity is bounded too");
        assert!(error.contains("RUN_ERL_LOG_ACTIVITY_MINUTES"), "{error}");
    }

    #[test]
    fn alive_timestamp_must_fit_run_erl_buffer() {
        // strftime(buf, 256, ...) fails when text plus terminator exceed 256 bytes.
        assert_eq!(alive_text(Some("x".repeat(255))), "x".repeat(255));
        assert_eq!(alive_text(Some("x".repeat(256))), ALIVE_FORMAT_FALLBACK);
        // An empty rendering is strftime's return value 0 as well.
        assert_eq!(alive_text(Some(String::new())), ALIVE_FORMAT_FALLBACK);
        assert_eq!(alive_text(None), ALIVE_FORMAT_FALLBACK);
        assert_eq!(alive_text(Some("Mon".to_owned())), "Mon");
    }

    #[test]
    fn heartbeat_config_matches_run_erl_defaults_and_derivation() {
        let defaults = HeartbeatConfig::from_lookup(|_| None).unwrap();
        assert_eq!(defaults.alive, Duration::from_secs(15 * 60));
        assert_eq!(defaults.activity, Duration::from_secs(5 * 60));
        assert_eq!(defaults.format, DEFAULT_LOG_ALIVE_FORMAT);
        assert!(!defaults.in_utc);

        // RUN_ERL_LOG_ALIVE_MINUTES also derives activity = alive/3.
        let derived = HeartbeatConfig::from_lookup(|name| {
            (name == "RUN_ERL_LOG_ALIVE_MINUTES").then(|| "30".to_string())
        })
        .unwrap();
        assert_eq!(derived.alive, Duration::from_secs(30 * 60));
        assert_eq!(derived.activity, Duration::from_secs(10 * 60));

        // alive/3 truncating to 0 is bumped to 1 minute (run_erl.c:290-292).
        let bumped = HeartbeatConfig::from_lookup(|name| {
            (name == "RUN_ERL_LOG_ALIVE_MINUTES").then(|| "2".to_string())
        })
        .unwrap();
        assert_eq!(bumped.activity, Duration::from_secs(60));

        // RUN_ERL_LOG_ACTIVITY_MINUTES overrides the derived value.
        let overrides = HashMap::from([
            ("RUN_ERL_LOG_ALIVE_MINUTES", "30".to_string()),
            ("RUN_ERL_LOG_ACTIVITY_MINUTES", "7".to_string()),
        ]);
        let both = HeartbeatConfig::from_lookup(|name| overrides.get(name).cloned()).unwrap();
        assert_eq!(both.activity, Duration::from_secs(7 * 60));

        // RUN_ERL_LOG_ALIVE_IN_UTC: set and not "0" selects gmtime.
        let utc = |value: &'static str| {
            HeartbeatConfig::from_lookup(move |name| {
                (name == "RUN_ERL_LOG_ALIVE_IN_UTC").then(|| value.to_string())
            })
            .unwrap()
            .in_utc
        };
        assert!(utc("1"));
        assert!(utc("yes"));
        assert!(!utc("0"));

        let custom = HeartbeatConfig::from_lookup(|name| {
            (name == "RUN_ERL_LOG_ALIVE_FORMAT").then(|| "%Y".to_string())
        })
        .unwrap();
        assert_eq!(custom.format, "%Y");

        // Zero / non-integer minutes and an over-long format are rejected before
        // the VM starts.
        for (name, value) in [
            ("RUN_ERL_LOG_ALIVE_MINUTES", "0"),
            ("RUN_ERL_LOG_ACTIVITY_MINUTES", "0"),
            ("RUN_ERL_LOG_ALIVE_MINUTES", "many"),
        ] {
            let error = HeartbeatConfig::from_lookup(|candidate| {
                (candidate == name).then(|| value.to_string())
            })
            .unwrap_err();
            assert!(error.contains(name), "{error}");
        }
        let too_long = "x".repeat(MAX_LOG_ALIVE_FORMAT + 1);
        let error = HeartbeatConfig::from_lookup(|name| {
            (name == "RUN_ERL_LOG_ALIVE_FORMAT").then(|| too_long.clone())
        })
        .unwrap_err();
        assert!(error.contains("RUN_ERL_LOG_ALIVE_FORMAT"), "{error}");
        let at_limit = "x".repeat(MAX_LOG_ALIVE_FORMAT);
        assert!(
            HeartbeatConfig::from_lookup(|name| {
                (name == "RUN_ERL_LOG_ALIVE_FORMAT").then(|| at_limit.clone())
            })
            .is_ok()
        );
    }

    /// The alive timestamp is rendered by the host `strftime` (via `date`), the
    /// libc formatter run_erl also uses. These are plumbing checks: the format
    /// and the RUN_ERL_LOG_ALIVE_IN_UTC zone reach the formatter. They are not
    /// an independent formatter oracle; the end-to-end run_erl log comparison
    /// lives in the ignored CLI suite.
    #[test]
    fn alive_timestamp_honors_format_and_utc() {
        // run_erl's gmtime `%Z` is glibc's "GMT" (coreutils `date -u` says
        // "UTC"); the formatter reproduces gmtime, so it must render "GMT".
        let mut config = test_heartbeat("%Z");
        config.in_utc = true;
        assert_eq!(format_alive_timestamp(&config), "GMT");

        // A literal format passes through with no trailing newline.
        assert_eq!(format_alive_timestamp(&test_heartbeat("PLAIN")), "PLAIN");

        // A specifier reaches the host formatter in the zero-offset zone. The
        // expectation samples the same host `date`, so a year boundary between
        // the two samples could differ; this checks plumbing, not formatting.
        let mut year = test_heartbeat("%Y");
        year.in_utc = true;
        let oracle = String::from_utf8_lossy(
            &Command::new("date")
                .env("TZ", "GMT0")
                .arg("+%Y")
                .output()
                .expect("run date oracle")
                .stdout,
        )
        .trim()
        .to_string();
        assert_eq!(format_alive_timestamp(&year), oracle);
    }

    /// The end-to-end termios state of the detached VM's controlling terminal is
    /// not observable through the `to_erl` pipe protocol, so this drives the
    /// exact rustix syscalls the supervisor makes on a real PTY slave and asserts
    /// the observable proxy: `tcgetattr` shows `IXON`/`IXOFF` cleared, with an
    /// unrelated input flag untouched. The OTP side of this parity is pinned by
    /// the ignored `stty` run_erl oracle in the CLI integration suite.
    #[test]
    fn disable_flow_control_clears_xon_xoff_on_a_real_pty() {
        use rustix::fs::{Mode, OFlags, open};
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
        use rustix::termios::{InputModes, OptionalActions, tcgetattr, tcsetattr};

        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let slave_name = ptsname(&master, Vec::new()).unwrap();
        let slave = open(&slave_name, OFlags::RDWR, Mode::empty()).unwrap();

        // Force both flow-control bits on, plus a control bit we expect kept.
        let mut termios = tcgetattr(&slave).unwrap();
        termios
            .input_modes
            .insert(InputModes::IXON | InputModes::IXOFF | InputModes::ICRNL);
        tcsetattr(&slave, OptionalActions::Now, &termios).unwrap();
        assert!(
            tcgetattr(&slave)
                .unwrap()
                .input_modes
                .contains(InputModes::IXON | InputModes::IXOFF)
        );

        disable_flow_control(&slave).unwrap();

        let after = tcgetattr(&slave).unwrap().input_modes;
        assert!(!after.contains(InputModes::IXON), "IXON must be cleared");
        assert!(!after.contains(InputModes::IXOFF), "IXOFF must be cleared");
        assert!(
            after.contains(InputModes::ICRNL),
            "unrelated input flags must be preserved"
        );
    }

    /// Build the exact fd arrangement `Supervisor::start` produces: a blocking
    /// PTY master, a `/bin/sh -c` child holding the slave as its stdio, and no
    /// slave copy retained by this process. Returns the master once the direct
    /// child has exited and been reaped.
    fn run_under_a_pty(command: &str) -> OwnedFd {
        use rustix::fs::{Mode, OFlags, open};
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let slave_name = ptsname(&master, Vec::new()).unwrap();
        let slave = open(&slave_name, OFlags::RDWR, Mode::empty()).unwrap();

        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(command)
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave))
            .spawn()
            .expect("spawn the shell under the PTY");
        child.wait().expect("reap the direct child");
        master
    }

    /// Run `read_pending` off-thread so a version that blocks fails the test
    /// instead of hanging it.
    fn read_pending_within(master: OwnedFd, budget: Duration) -> Result<Vec<u8>, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_pending(&master, MAX_CLIENT_BACKLOG));
        });
        rx.recv_timeout(budget).unwrap_or_else(|_| {
            panic!(
                "the post-exit PTY flush must return within {budget:?}; it is still parked, \
                 which is what an unguarded blocking read does when a grandchild holds the slave"
            )
        })
    }

    /// The supervisor's post-exit flush must not wait on a process the command
    /// left behind.
    ///
    /// A PTY master reports end-of-file only when the LAST slave fd closes, and
    /// the master here is a blocking fd, so an unguarded `read` after the direct
    /// child exits parks forever whenever a grandchild inherited the slave.
    /// `run_erl` then never reports the VM gone, never unlinks its FIFO pair,
    /// and never exits.
    ///
    /// The control case pins the other half: with nothing holding the slave the
    /// master hangs up (`EIO` on Linux) and both versions return, so the
    /// grandchild case is the only thing this test can be measuring.
    #[test]
    fn post_exit_flush_returns_while_a_grandchild_still_holds_the_pty_slave() {
        // Control: no grandchild. The master hangs up on its own.
        let control = run_under_a_pty("printf control-output");
        let drained = read_pending_within(control, Duration::from_secs(10))
            .expect("the flush must succeed when the master hangs up");
        assert_eq!(
            drained, b"control-output",
            "the flush must still deliver what the VM wrote before exiting"
        );

        // Subject: the command backgrounds a process that outlives it, so the
        // slave stays open and the master never reports EOF. Pre-fix the read
        // parked here and the budget below expired.
        let subject = run_under_a_pty("printf subject-output; sleep 60 & echo \" bg=$!\"");
        let drained = read_pending_within(subject, Duration::from_secs(10))
            .expect("the flush must succeed while a grandchild holds the slave");
        let text = String::from_utf8_lossy(&drained).to_string();
        assert!(
            text.contains("subject-output"),
            "the flush must still deliver what the VM wrote before exiting, got {text:?}"
        );

        // Reap the grandchild rather than leaving a minute of `sleep` behind.
        let grandchild: i32 = text
            .split("bg=")
            .nth(1)
            .expect("the shell reports the backgrounded pid")
            .trim()
            .parse()
            .expect("the backgrounded pid is an integer");
        let _ = kill_process(
            Pid::from_raw(grandchild).expect("a live pid is non-zero"),
            Signal::KILL,
        );
    }

    #[test]
    fn control_parser_bounds_unterminated_frames_and_requires_reattach() {
        let mut control = PipeControl::new();
        let mut frame = b"\x1b_".to_vec();
        frame.resize(MAX_CONTROL_FRAME, b'x');

        assert_eq!(control.push(&frame), ControlRead::default());
        assert_eq!(control.pending.len(), MAX_CONTROL_FRAME);
        assert_eq!(control.push(b"x").events, vec![ControlEvent::Overflow]);
        assert!(control.pending.is_empty());

        assert_eq!(control.push(b"System.halt(0)\n"), ControlRead::default());
        assert_eq!(control.push(b"\x1b"), ControlRead::default());
        assert_eq!(control.push(b"l").events, vec![ControlEvent::Attach]);
    }

    #[test]
    fn control_parser_bounds_frames_completed_across_reads() {
        let mut control = PipeControl::new();
        let mut frame = b"\x1b_".to_vec();
        frame.resize(MAX_CONTROL_FRAME - 2, b'x');
        assert_eq!(control.push(&frame), ControlRead::default());
        // The terminator lands exactly on the bound: accepted.
        assert_eq!(
            control.push(b"\x1b\\").events,
            vec![ControlEvent::Frame(vec![b'x'; MAX_CONTROL_FRAME - 4])]
        );

        // One byte more, completed by a later read, overflows instead.
        frame.push(b'x');
        assert_eq!(control.push(&frame), ControlRead::default());
        assert_eq!(control.push(b"\x1b\\").events, vec![ControlEvent::Overflow]);
        assert!(control.pending.is_empty());
    }

    #[test]
    fn control_parser_accepts_fragmented_frames_within_the_bound() {
        let mut control = PipeControl::new();

        assert_eq!(control.push(b"\x1b_winsize=80,"), ControlRead::default());
        assert_eq!(
            control.push(b"24\x1b\\hello"),
            ControlRead {
                events: vec![ControlEvent::Frame(b"winsize=80,24".to_vec())],
                plain: b"hello".to_vec(),
            }
        );
    }

    #[test]
    fn a_supervisor_stopped_during_startup_retires_its_pipe_pair() {
        let directory = tempfile::tempdir().unwrap();
        let pipes = directory.path().join("pipes");
        let args = InternalArgs {
            tool: "run_erl".to_owned(),
            target: PipeTarget::Directory(pipes.clone()),
            log_dir: directory.path().join("log"),
            ready_path: directory.path().join("ready.sock"),
            mode: LaunchMode::Foreground,
            child_args: vec!["true".to_owned()],
        };
        let stop_requested = AtomicBool::new(true);

        let error = Supervisor::start(&args, &stop_requested).err().unwrap();

        assert!(error.contains("cancelled"), "{error}");
        let leftover: Vec<_> = std::fs::read_dir(&pipes).unwrap().collect();
        assert!(leftover.is_empty(), "{leftover:?}");
    }

    /// Kills and reaps a test's child shell whatever way the test ends.
    struct ChildGuard(Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A shell that creates `ready` once its `TERM` trap is in place, and
    /// creates `stopped` when it is terminated. The paths are passed as
    /// arguments, never interpolated into the script.
    fn spawn_term_trap_shell(ready: &Path, stopped: &Path) -> ChildGuard {
        let script = r#"trap 'touch "$2"; exit 0' TERM; touch "$1"; while :; do sleep 0.05; done"#;
        let child = Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(ready)
            .arg(stopped)
            .spawn()
            .unwrap();
        let guard = ChildGuard(child);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "the shell never installed its trap"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        guard
    }

    #[test]
    fn a_supervisor_that_never_reported_ready_is_asked_to_stop_before_it_is_killed() {
        let directory = tempfile::tempdir().unwrap();
        let stopped = directory.path().join("stopped");
        let mut supervisor =
            spawn_term_trap_shell(&directory.path().join("ready dir's file"), &stopped);

        stop_supervisor(&mut supervisor.0);

        assert!(stopped.exists(), "the supervisor never got to unwind");
        assert!(supervisor.0.try_wait().unwrap().is_some());
    }

    #[test]
    fn a_signal_sent_to_the_foreground_launcher_reaches_its_supervisor() {
        let directory = tempfile::tempdir().unwrap();
        let stopped = directory.path().join("stopped");
        let mut supervisor = spawn_term_trap_shell(&directory.path().join("ready"), &stopped);
        let relay = SignalRelay::install().unwrap();

        // The launcher's own pid is the only one signalled, as when a caller
        // signals the foreground command.
        kill_process(rustix::process::getpid(), Signal::TERM).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            relay.forward(&supervisor.0);
            if let Some(status) = supervisor.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the supervisor never stopped after the signal"
            );
            std::thread::sleep(Duration::from_millis(20));
        };

        assert!(status.success(), "{status}");
        assert!(stopped.exists(), "the supervisor never saw the signal");
    }

    #[test]
    fn a_stalled_startup_status_ends_at_the_deadline() {
        let (reader, _writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut supervisor = ChildGuard(Command::new("sleep").arg("30").spawn().unwrap());

        let started = Instant::now();
        let error = read_ready_status(
            reader,
            &mut supervisor.0,
            None,
            Instant::now() + Duration::from_millis(100),
        )
        .unwrap_err();

        assert!(error.contains("timed out"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(
            supervisor.0.try_wait().unwrap().is_some(),
            "the supervisor was stopped"
        );
    }

    #[test]
    fn startup_status_is_read_only_up_to_its_bound() {
        let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut supervisor = ChildGuard(Command::new("true").spawn().unwrap());
        let sender = std::thread::spawn(move || {
            let mut flood = b"error\n".to_vec();
            flood.extend(std::iter::repeat_n(b'x', MAX_READY_MESSAGE * 2));
            let _ = writer.write_all(&flood);
        });

        let error = read_ready_status(
            reader,
            &mut supervisor.0,
            None,
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap_err();

        assert!(
            error.starts_with('x') && error.len() < MAX_READY_MESSAGE,
            "{}",
            error.len()
        );
        drop(supervisor);
        let _ = sender.join();
    }

    #[test]
    fn a_killed_supervisors_pipe_pair_is_retired_from_its_record() {
        let directory = tempfile::tempdir().unwrap();
        let launcher = directory.path().join("launcher");
        std::fs::create_dir(&launcher).unwrap();
        let (read, write) = create_named_pipe_pair(&directory.path().join("pair")).unwrap();
        let owner = PipePair::open(read.clone(), write.clone()).unwrap();
        owner.record_for_launcher(&launcher);
        // `SIGKILL` runs no destructor.
        std::mem::forget(owner);
        // Another entry took one name over before the launcher got to it.
        std::fs::remove_file(&read).unwrap();
        std::fs::write(&read, b"not ours").unwrap();

        assert!(retire_recorded_pipes(&launcher).is_empty());

        assert!(!write.exists(), "the owned endpoint is retired");
        assert_eq!(std::fs::read(&read).unwrap(), b"not ours");
        // Nothing recorded, nothing to do.
        assert!(retire_recorded_pipes(directory.path()).is_empty());
    }

    #[test]
    fn the_opened_input_descriptor_must_be_the_recorded_fifo() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("input");
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
        let recorded = fifo_identity(&path).unwrap();
        assert!(open_input(&path, recorded).is_ok());

        // A different FIFO now carries the name.
        std::fs::remove_file(&path).unwrap();
        let spacer = directory.path().join("spacer");
        mkfifoat(CWD, &spacer, Mode::RUSR | Mode::WUSR).unwrap();
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
        assert_ne!(fifo_identity(&path).unwrap(), recorded);
        let error = open_input(&path, recorded).unwrap_err();
        assert!(error.contains("replaced while"), "{error}");
        assert!(
            path.exists(),
            "an entry that is not the recorded FIFO is left in place"
        );
    }

    #[test]
    fn unlink_refuses_what_is_not_the_recorded_fifo_and_reports_inspection_errors() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("endpoint");
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
        let recorded = fifo_identity(&path).unwrap();

        assert_eq!(
            unlink_if_owned(&path, (recorded.0, recorded.1 + 1)),
            Ok(Retired::Replaced)
        );
        assert!(path.exists());
        assert_eq!(unlink_if_owned(&path, recorded), Ok(Retired::Removed));
        assert_eq!(unlink_if_owned(&path, recorded), Ok(Retired::Gone));

        // A regular file with a FIFO's identity numbers is still no FIFO.
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(
            unlink_if_owned(&path, fifo_identity_of(&path)),
            Ok(Retired::Replaced)
        );
        // An error other than NotFound is a problem, not a retired entry.
        let beneath_a_file = path.join("child");
        let error = unlink_if_owned(&beneath_a_file, recorded).unwrap_err();
        assert!(error.contains("cannot inspect"), "{error}");
    }

    fn fifo_identity_of(path: &Path) -> FifoId {
        let metadata = std::fs::symlink_metadata(path).unwrap();
        (metadata.dev(), metadata.ino())
    }

    #[test]
    fn a_fifo_at_the_status_log_name_is_refused_without_blocking() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("run_erl.log");
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();

        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(append_log(&path).map(|_| ()));
        });

        let outcome = receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("opening a FIFO as the status log must not block");
        assert!(outcome.is_err());
    }

    #[test]
    fn retiring_a_pipe_pair_removes_what_it_owns_and_reports_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().join("pair");
        let (read, write) = create_named_pipe_pair(&base).unwrap();
        let owner = PipePair::open(read.clone(), write.clone()).unwrap();
        assert!(owner.retire().is_empty());
        assert!(!read.exists() && !write.exists());
        // Retiring again, or dropping afterwards, finds nothing to do.
        assert!(owner.retire().is_empty());
    }

    #[test]
    fn retiring_a_pipe_pair_leaves_an_entry_that_replaced_its_endpoint() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().join("pair");
        let (read, write) = create_named_pipe_pair(&base).unwrap();
        let owner = PipePair::open(read.clone(), write.clone()).unwrap();
        // Another owner's entry now carries this endpoint's name.
        std::fs::remove_file(&read).unwrap();
        std::fs::write(&read, b"not ours").unwrap();

        let problems = owner.retire();

        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("replaced by another entry"),
            "{problems:?}"
        );
        assert_eq!(std::fs::read(&read).unwrap(), b"not ours");
        assert!(!write.exists(), "the endpoint it still owns is retired");
    }

    #[test]
    fn the_private_invocation_carries_the_launch_mode() {
        let invocation = |mode: &str| -> Vec<String> {
            [
                "elixir",
                "dir",
                "/pipes/",
                "/logs",
                "/ready.sock",
                mode,
                "--",
                "-e",
                "1",
            ]
            .map(str::to_owned)
            .to_vec()
        };
        let parsed = InternalArgs::parse(&invocation("foreground")).ok().unwrap();
        assert_eq!(parsed.mode, LaunchMode::Foreground);
        assert_eq!(parsed.child_args, ["-e", "1"]);
        let parsed = InternalArgs::parse(&invocation("daemon")).ok().unwrap();
        assert_eq!(parsed.mode, LaunchMode::Daemon);
        assert!(InternalArgs::parse(&invocation("sideways")).is_err());
        for mode in [LaunchMode::Daemon, LaunchMode::Foreground] {
            assert_eq!(invocation(mode.token())[5], mode.token());
        }
        assert!(LaunchMode::Daemon.detaches_session());
        assert!(!LaunchMode::Foreground.detaches_session());
    }

    #[test]
    fn banner_intervals_are_read_whatever_their_endpoints() {
        let banner = |text: &[u8]| OutputNegotiation::default().push(text);
        for (text, high, low) in [
            (&b"[run_erl v1-0]\n"[..], 1, 0),
            (b"[run_erl v2-1]\n", 2, 1),
            (b"[run_erl v0-0]\n", 0, 0),
            (b"[run_erl v3-2 extra]\n", 3, 2),
        ] {
            assert_eq!(
                banner(text),
                NegotiationStep::Banner {
                    high,
                    low,
                    rest: Vec::new()
                },
                "{}",
                String::from_utf8_lossy(text)
            );
        }
        assert_eq!(
            banner(b"[run_erl v1-0]\n1> "),
            NegotiationStep::Banner {
                high: 1,
                low: 0,
                rest: b"1> ".to_vec()
            }
        );
    }

    #[test]
    fn the_common_protocol_version_is_the_highest_both_ends_speak() {
        assert_eq!(common_protocol_version(1, 0), Some(1));
        assert_eq!(common_protocol_version(2, 1), Some(1));
        assert_eq!(common_protocol_version(0, 0), Some(0));
        assert_eq!(common_protocol_version(3, 2), None);
        assert_eq!(common_protocol_version(9, 2), None);
    }

    #[test]
    fn output_that_is_not_a_banner_is_released_at_once() {
        for text in [
            &b"1> "[..],
            b"[other]\n",
            b"[run_erl x1-0]\n",
            b"[run_erl v1]\n",
        ] {
            let mut negotiation = OutputNegotiation::default();
            assert_eq!(
                negotiation.push(text),
                NegotiationStep::Plain(text.to_vec()),
                "{}",
                String::from_utf8_lossy(text)
            );
            assert!(negotiation.is_empty());
        }
        let long = [b"[run_erl v1".as_slice(), &[b'0'; 200]].concat();
        assert_eq!(
            OutputNegotiation::default().push(&long),
            NegotiationStep::Plain(long)
        );
    }

    #[test]
    fn a_banner_split_across_reads_still_negotiates() {
        let mut negotiation = OutputNegotiation::default();
        assert_eq!(negotiation.push(b"[run"), NegotiationStep::Pending);
        assert_eq!(negotiation.push(b"_erl v1-"), NegotiationStep::Pending);
        assert_eq!(
            negotiation.push(b"0]\nhi"),
            NegotiationStep::Banner {
                high: 1,
                low: 0,
                rest: b"hi".to_vec()
            }
        );
    }

    #[test]
    fn pending_negotiation_bytes_are_handed_back_at_end_of_stream() {
        let mut negotiation = OutputNegotiation::default();
        assert_eq!(negotiation.push(b"[run_erl v1-"), NegotiationStep::Pending);
        assert!(!negotiation.is_empty());
        assert_eq!(negotiation.finish(), b"[run_erl v1-");
        assert!(negotiation.is_empty());
        assert!(negotiation.finish().is_empty());
    }

    #[test]
    fn a_prompt_that_only_starts_like_a_banner_is_released_at_once() {
        for prompt in [
            &b"[run_erl vX"[..],
            b"[run_erl v1x",
            b"[run_erl v1-x",
            b"[run_erl v-1",
            b"[run_erl v] ",
            b"[run_erl v4294967296",
            b"[run_erl v1-4294967296",
        ] {
            let mut negotiation = OutputNegotiation::default();
            assert_eq!(
                negotiation.push(prompt),
                NegotiationStep::Plain(prompt.to_vec()),
                "{}",
                String::from_utf8_lossy(prompt)
            );
            assert!(negotiation.is_empty());
        }
        // A genuine banner still waits for its end, however it is split.
        let mut negotiation = OutputNegotiation::default();
        assert_eq!(negotiation.push(b"[run_erl v"), NegotiationStep::Pending);
        assert_eq!(negotiation.push(b"1"), NegotiationStep::Pending);
        assert_eq!(negotiation.push(b"-0"), NegotiationStep::Pending);
    }

    #[test]
    fn window_size_frames_need_a_negotiated_level_of_one_or_more() {
        assert!(!resize_enabled(None));
        // No banner, or a peer that only speaks level 0.
        assert!(!resize_enabled(Some(0)));
        assert!(resize_enabled(Some(1)));
        assert_eq!(common_protocol_version(0, 0), Some(0));
        assert!(!resize_enabled(common_protocol_version(0, 0)));
        assert!(resize_enabled(common_protocol_version(1, 0)));
    }

    #[test]
    fn run_erl_interrupt_requires_a_single_ctrl_c_byte() {
        assert!(is_run_erl_interrupt(b"\x03"));
        assert!(!is_run_erl_interrupt(b"prefix\x03"));
        assert!(!is_run_erl_interrupt(b"\x03suffix"));
        assert!(!is_run_erl_interrupt(b"\x03\x03"));
        assert!(!is_run_erl_interrupt(b""));
    }

    /// Ctrl-C is classified once over the plain bytes of a whole FIFO read,
    /// after its frames are stripped, as run_erl.c:742-746 does: a read that is
    /// only Ctrl-C, alone or beside a frame, interrupts, while Ctrl-C with any
    /// other plain byte in the same read is written to the PTY.
    #[test]
    fn run_erl_interrupt_applies_to_the_plain_bytes_of_one_read() {
        let plain = |bytes: &[u8]| PipeControl::new().push(bytes).plain;

        assert!(is_run_erl_interrupt(&plain(b"\x03")));
        assert!(is_run_erl_interrupt(&plain(
            b"\x1b_winsize=80,24\x1b\\\x03"
        )));
        assert!(!is_run_erl_interrupt(&plain(b"io:format(x).\x03")));

        let mixed = PipeControl::new().push(b"x\x1b_winsize=80,24\x1b\\\x03");
        assert_eq!(
            mixed.events,
            vec![ControlEvent::Frame(b"winsize=80,24".to_vec())]
        );
        assert_eq!(mixed.plain, b"x\x03");
        assert!(!is_run_erl_interrupt(&mixed.plain));
    }

    #[test]
    fn log_configuration_matches_otp_defaults_and_bounds() {
        assert_eq!(
            LogConfig::from_lookup(|_| None).unwrap(),
            // run_erl.c DEFAULT_LOG_GENERATIONS and DEFAULT_LOG_MAXSIZE.
            LogConfig {
                generations: 5,
                max_size: 100_000,
            }
        );

        let values = HashMap::from([
            ("RUN_ERL_LOG_GENERATIONS", "17".to_string()),
            ("RUN_ERL_LOG_MAXSIZE", "4096".to_string()),
        ]);
        assert_eq!(
            LogConfig::from_lookup(|name| values.get(name).cloned()).unwrap(),
            LogConfig {
                generations: 17,
                max_size: 4096,
            }
        );

        for (name, value) in [
            ("RUN_ERL_LOG_GENERATIONS", "1"),
            ("RUN_ERL_LOG_GENERATIONS", "1001"),
            ("RUN_ERL_LOG_MAXSIZE", "999"),
            ("RUN_ERL_LOG_MAXSIZE", "1073741825"),
            ("RUN_ERL_LOG_MAXSIZE", "many"),
        ] {
            let error =
                LogConfig::from_lookup(|candidate| (candidate == name).then(|| value.to_string()))
                    .unwrap_err();
            assert!(error.contains(name), "{error}");
        }
    }

    #[test]
    fn detached_output_rotates_through_a_bounded_generation_set() {
        let temp = tempfile::tempdir().unwrap();
        let mut log = RotatingLog::open(
            temp.path(),
            LogConfig {
                generations: 3,
                max_size: 1000,
            },
            // A literal (no-specifier) format keeps every generation header a
            // fixed length so the byte accounting below stays deterministic.
            test_heartbeat("STAMP"),
        )
        .unwrap();

        log.write_chunk(&vec![b'a'; 800]).unwrap();
        log.write_chunk(&vec![b'b'; 300]).unwrap();
        log.write_chunk(&vec![b'c'; 800]).unwrap();
        log.write_chunk(&vec![b'd'; 800]).unwrap();
        drop(log);

        assert!(!temp.path().join("erlang.log.2").exists());
        let first = std::fs::read(temp.path().join("erlang.log.1")).unwrap();
        let third = std::fs::read(temp.path().join("erlang.log.3")).unwrap();
        assert!(first.ends_with(&vec![b'd'; 800]));
        assert!(third.ends_with(&vec![b'c'; 800]));
        assert!(first.len() <= 1000);
        assert!(third.len() <= 1000);
    }

    /// A single write larger than a generation's capacity is not split: like
    /// run_erl.c `write_to_log`, it opens the next generation and lands whole.
    #[test]
    fn oversized_write_lands_whole_in_the_next_generation() {
        let temp = tempfile::tempdir().unwrap();
        let mut log = RotatingLog::open(
            temp.path(),
            LogConfig {
                generations: 3,
                max_size: 1000,
            },
            test_heartbeat("STAMP"),
        )
        .unwrap();

        log.write_chunk(&vec![b'z'; 1500]).unwrap();
        drop(log);

        let first = std::fs::read(temp.path().join("erlang.log.1")).unwrap();
        let second = std::fs::read(temp.path().join("erlang.log.2")).unwrap();
        assert!(!first.contains(&b'z'));
        assert!(second.ends_with(&vec![b'z'; 1500]));
        assert!(second.len() > 1000);
    }

    #[test]
    fn to_erl_directory_selects_the_highest_numbered_pipe_name() {
        let temp = tempfile::TempDir::new().unwrap();
        for name in [
            "erlang.pipe.2.r",
            "erlang.pipe.2.w",
            "erlang.pipe.11.r",
            "erlang.pipe.11.w",
            "erlang.pipe.not-a-number.r",
        ] {
            std::fs::write(temp.path().join(name), []).unwrap();
        }
        let requested = format!("{}/", temp.path().display());
        assert_eq!(
            resolve_to_erl_pipe(&requested).unwrap(),
            temp.path().join("erlang.pipe.11")
        );
        assert_eq!(
            resolve_to_erl_pipe("/explicit/erlang.pipe.7").unwrap(),
            PathBuf::from("/explicit/erlang.pipe.7")
        );
    }

    /// A second named run refuses a pair whose owner is live, and a run racing
    /// the owner's retirement never adopts names the owner then unlinks.
    #[test]
    fn named_pipe_pair_is_never_adopted_while_its_owner_retires() {
        let temp = tempfile::TempDir::new().unwrap();
        let base = temp.path().join("erlang.pipe");

        let (read, write) = create_named_pipe_pair(&base).unwrap();
        let owner = PipePair::open(read, write).unwrap();
        let refusal = create_named_pipe_pair(&base).unwrap_err();
        assert!(
            refusal.starts_with("Erlang already running on pipe "),
            "{refusal}"
        );
        drop(owner);

        for _ in 0..2000 {
            let (read, write) = create_named_pipe_pair(&base).unwrap();
            let owner = PipePair::open(read, write).unwrap();
            let probe_base = base.clone();
            let second = std::thread::spawn(move || {
                loop {
                    if let Ok(pair) = create_named_pipe_pair(&probe_base) {
                        return pair;
                    }
                }
            });
            drop(owner);
            // The probed write FIFO is the ownership witness. The read FIFO is
            // reused before that probe, so it can still be unlinked by the
            // retiring owner, as run_erl's create-then-probe order allows.
            let (read, write) = second.join().unwrap();
            assert!(
                write.exists(),
                "the retiring owner unlinked a write FIFO the second run adopted"
            );
            let _ = std::fs::remove_file(read);
            std::fs::remove_file(write).unwrap();
        }
    }

    #[test]
    fn run_erl_allocates_above_stale_endpoints_so_to_erl_finds_the_live_pair() {
        let temp = tempfile::TempDir::new().unwrap();
        // A crashed older supervisor may leave a complete or partial higher
        // pair behind. Reusing the first hole would make directory-form
        // `to_erl` select that stale maximum instead of the new live pair.
        for name in ["erlang.pipe.2.r", "erlang.pipe.2.w", "erlang.pipe.4.w"] {
            std::fs::write(temp.path().join(name), []).unwrap();
        }

        let (read, write) =
            create_pipe_pair(&PipeTarget::Directory(temp.path().to_path_buf())).unwrap();
        assert_eq!(read, temp.path().join("erlang.pipe.5.r"));
        assert_eq!(write, temp.path().join("erlang.pipe.5.w"));
        let requested = format!("{}/", temp.path().display());
        assert_eq!(
            resolve_to_erl_pipe(&requested).unwrap(),
            temp.path().join("erlang.pipe.5")
        );
        assert!(temp.path().join("erlang.pipe.2.r").exists());
        assert!(temp.path().join("erlang.pipe.4.w").exists());
    }

    #[test]
    fn run_erl_pipe_number_overflow_is_a_loud_error() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(temp.path().join(format!("erlang.pipe.{}.r", u64::MAX)), []).unwrap();

        let error =
            create_pipe_pair(&PipeTarget::Directory(temp.path().to_path_buf())).unwrap_err();
        assert!(error.contains("pipe number overflow"), "{error}");
    }

    /// The rendering path itself, not only its length check: GNU `date` pads a
    /// numeric field to the requested width, so the year reaches the limit at
    /// exactly the widths below.
    #[cfg(target_os = "linux")]
    #[test]
    fn rendered_timestamp_is_bounded_at_the_run_erl_buffer() {
        let at_limit = alive_text(strftime_via_date("%255Y", false));
        assert_eq!(at_limit.len(), 255);
        assert_ne!(at_limit, ALIVE_FORMAT_FALLBACK);
        for format in ["%256Y", "%257Y", "%2000000000Y"] {
            assert_eq!(strftime_via_date(format, false), None, "{format}");
            assert_eq!(
                alive_text(strftime_via_date(format, false)),
                ALIVE_FORMAT_FALLBACK,
                "{format}"
            );
        }
    }

    #[test]
    fn date_formatting_keeps_line_breaks_the_format_produces() {
        assert_eq!(strftime_via_date("x%n", false).as_deref(), Some("x\n"));
        assert_eq!(strftime_via_date("x", false).as_deref(), Some("x"));
    }

    #[test]
    fn pty_descriptors_are_not_inherited_by_the_vm() {
        let (master, slave, _) = open_pty().expect("allocate PTY");
        for fd in [&master, &slave] {
            let flags = rustix::io::fcntl_getfd(fd).expect("read descriptor flags");
            assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
        }
    }

    #[test]
    fn post_exit_drain_never_reads_past_its_limit() {
        // Datagrams keep each read short, so the second read is offered more
        // bytes than the limit leaves room for.
        let (reader, writer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        writer.send(&[b'a'; 100]).unwrap();
        writer.send(&[b'b'; 100]).unwrap();
        let pending = read_pending(&OwnedFd::from(reader), 150).unwrap();
        assert_eq!(pending.len(), 150);
    }

    #[test]
    fn named_pipe_refuses_an_existing_endpoint_that_is_not_a_fifo() {
        let temp = tempfile::TempDir::new().unwrap();
        let base = temp.path().join("node");
        let read = temp.path().join("node.r");
        let write = temp.path().join("node.w");
        let elsewhere = temp.path().join("other.r");
        mkfifoat(CWD, &elsewhere, Mode::RUSR | Mode::WUSR).unwrap();

        // A regular file, and a symlink to another session's FIFO, at `.r`.
        std::fs::write(&read, []).unwrap();
        let error = create_pipe_pair(&PipeTarget::Named(base.clone())).unwrap_err();
        assert!(error.contains("exists and is not a FIFO"), "{error}");
        std::fs::remove_file(&read).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &read).unwrap();
        let error = create_pipe_pair(&PipeTarget::Named(base.clone())).unwrap_err();
        assert!(error.contains("exists and is not a FIFO"), "{error}");
        std::fs::remove_file(&read).unwrap();

        // A regular file at `.w` is refused before the occupancy probe, which
        // would otherwise open it and report a running node.
        std::fs::write(&write, []).unwrap();
        let error = create_pipe_pair(&PipeTarget::Named(base)).unwrap_err();
        assert!(error.contains("exists and is not a FIFO"), "{error}");
    }

    #[test]
    fn a_fifo_at_a_log_name_is_refused_without_blocking() {
        let temp = tempfile::tempdir().unwrap();
        mkfifoat(
            CWD,
            temp.path().join("erlang.log.1"),
            Mode::RUSR | Mode::WUSR,
        )
        .unwrap();
        let config = LogConfig {
            generations: 3,
            max_size: 1000,
        };

        let Err(error) = RotatingLog::open(temp.path(), config, test_heartbeat("STAMP")) else {
            panic!("a FIFO is not a log file");
        };
        assert!(error.contains("erlang.log.1"), "{error}");
    }

    #[test]
    fn named_pipe_failure_retires_only_the_endpoint_it_created() {
        let temp = tempfile::TempDir::new().unwrap();
        let base = temp.path().join("node");
        let read = temp.path().join("node.r");
        // A directory where the input FIFO belongs makes the second endpoint fail.
        std::fs::create_dir(temp.path().join("node.w")).unwrap();

        create_pipe_pair(&PipeTarget::Named(base.clone())).unwrap_err();
        assert!(!read.exists(), "a FIFO this run created must be removed");

        mkfifoat(CWD, &read, Mode::RUSR | Mode::WUSR).unwrap();
        create_pipe_pair(&PipeTarget::Named(base)).unwrap_err();
        assert!(read.exists(), "a reused FIFO must be left in place");
    }
}
