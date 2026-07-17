//! Detached Elixir/IEx launcher compatible with OTP's `run_erl`/`to_erl`
//! pipe protocol.

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::OwnedFd;
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use rustix::process::{Pid, Signal, kill_process, setsid};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use crate::{EXIT_SUCCESS, EXIT_USAGE};

const INTERNAL_MODE: &str = "__dreamvm_pipe_to_supervisor";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CLIENT_BACKLOG: usize = 1024 * 1024;
const MAX_CONTROL_FRAME: usize = 8192;
const DEFAULT_LOG_GENERATIONS: usize = 5;
const MIN_LOG_GENERATIONS: usize = 2;
const MAX_LOG_GENERATIONS: usize = 1000;
const DEFAULT_LOG_MAX_SIZE: usize = 100_000;
const MIN_LOG_MAX_SIZE: usize = 1000;
const MAX_LOG_MAX_SIZE: usize = 1 << 30;
const POLL_INTERVAL: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 100_000_000,
};

/// Re-execute this application as a detached supervisor and wait until it has
/// created the PTY, FIFO pair, log, and VM child. The caller then returns while
/// the supervisor owns the child lifecycle.
pub(super) fn launch(
    tool: &str,
    pipe_dir: PathBuf,
    log_dir: PathBuf,
    child_args: Vec<String>,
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
        .arg0("dreamvm-pipe-supervisor")
        .arg(INTERNAL_MODE)
        .arg(tool)
        .arg(&pipe_dir)
        .arg(&log_dir)
        .arg(&ready_path)
        .arg("--")
        .args(child_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut supervisor = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return launch_error(tool, format!("cannot start detached supervisor: {error}"));
        }
    };

    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let mut message = String::new();
                if let Err(error) = stream.read_to_string(&mut message) {
                    let _ = supervisor.kill();
                    let _ = supervisor.wait();
                    return launch_error(tool, format!("cannot read supervisor status: {error}"));
                }
                if message == "ok\n" {
                    return ExitCode::from(EXIT_SUCCESS);
                }
                let _ = supervisor.wait();
                let detail = message
                    .strip_prefix("error\n")
                    .unwrap_or("detached supervisor failed without a diagnostic")
                    .trim_end();
                return launch_error(tool, detail.to_string());
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => {
                let _ = supervisor.kill();
                let _ = supervisor.wait();
                return launch_error(tool, format!("cannot accept supervisor status: {error}"));
            }
        }

        match supervisor.try_wait() {
            Ok(Some(status)) => {
                return launch_error(
                    tool,
                    format!("detached supervisor exited before startup completed ({status})"),
                );
            }
            Ok(None) => {}
            Err(error) => {
                return launch_error(tool, format!("cannot inspect detached supervisor: {error}"));
            }
        }
        if Instant::now() >= deadline {
            let _ = supervisor.kill();
            let _ = supervisor.wait();
            return launch_error(
                tool,
                "timed out waiting for detached supervisor".to_string(),
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn launch_error(tool: &str, detail: String) -> ExitCode {
    eprintln!("dream: {tool}: --pipe-to: {detail}");
    ExitCode::from(EXIT_USAGE)
}

/// Enter the private supervisor mode before normal basename or Clap dispatch.
pub(super) fn maybe_run_internal_supervisor() -> Option<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some(INTERNAL_MODE) {
        return None;
    }

    let exit = match InternalArgs::parse(&args) {
        Ok(args) => run_supervisor(args),
        Err(message) => {
            eprintln!("dreamvm internal pipe supervisor: {message}");
            ExitCode::from(EXIT_USAGE)
        }
    };
    Some(exit)
}

struct InternalArgs {
    tool: String,
    pipe_dir: PathBuf,
    log_dir: PathBuf,
    ready_path: PathBuf,
    child_args: Vec<String>,
}

impl InternalArgs {
    fn parse(args: &[String]) -> Result<Self, &'static str> {
        if args.len() < 6 || args.get(5).map(String::as_str) != Some("--") {
            return Err("malformed private invocation");
        }
        let tool = args[1].clone();
        if !matches!(tool.as_str(), "elixir" | "elixirc" | "iex") {
            return Err("unknown detached tool");
        }
        Ok(Self {
            tool,
            pipe_dir: PathBuf::from(&args[2]),
            log_dir: PathBuf::from(&args[3]),
            ready_path: PathBuf::from(&args[4]),
            child_args: args[6..].to_vec(),
        })
    }
}

fn run_supervisor(args: InternalArgs) -> ExitCode {
    // A fresh session makes the PTY slave this supervisor's controlling
    // terminal without retaining the launching shell's session.
    if let Err(error) = setsid() {
        let _ = report_ready(
            &args.ready_path,
            Err(format!("cannot detach session: {error}")),
        );
        return ExitCode::FAILURE;
    }

    let mut supervisor = match Supervisor::start(&args) {
        Ok(supervisor) => supervisor,
        Err(error) => {
            let _ = report_ready(&args.ready_path, Err(error));
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = report_ready(&args.ready_path, Ok(())) {
        let _ = writeln!(supervisor.status_log, "readiness report failed: {error}");
        let _ = supervisor.child.kill();
        let _ = supervisor.child.wait();
        return ExitCode::FAILURE;
    }

    if let Err(error) = supervisor.drive() {
        let _ = writeln!(supervisor.status_log, "supervisor failed: {error}");
        let _ = supervisor.child.kill();
        let _ = supervisor.child.wait();
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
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
    Input(Vec<u8>),
    Overflow,
}

/// Incremental parser for the small application-program-command stream used
/// by `to_erl`. An unterminated frame is retained across FIFO reads, but never
/// beyond [`MAX_CONTROL_FRAME`]. After an overflow, bytes are discarded until
/// a fresh attach handshake arrives so attacker-controlled residue cannot
/// reach the PTY as shell input.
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

    fn push(&mut self, bytes: &[u8]) -> Vec<ControlEvent> {
        self.pending.extend_from_slice(bytes);
        let mut events = Vec::new();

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
                return events;
            };
            self.pending.drain(..attach);
            self.require_handshake = false;
        }

        loop {
            if self.pending.starts_with(b"\x1bl") {
                self.pending.drain(..2);
                events.push(ControlEvent::Attach);
                continue;
            }

            if self.pending.starts_with(b"\x1b_") {
                let end = self
                    .pending
                    .windows(2)
                    .position(|window| window == b"\x1b\\");
                if let Some(end) = end {
                    let payload = self.pending[2..end].to_vec();
                    self.pending.drain(..end + 2);
                    events.push(ControlEvent::Frame(payload));
                    continue;
                }
                if self.pending.len() > MAX_CONTROL_FRAME {
                    self.detach();
                    events.push(ControlEvent::Overflow);
                }
                return events;
            }

            if self.pending.is_empty() || self.pending == b"\x1b" {
                return events;
            }
            let stop = self
                .pending
                .iter()
                .position(|byte| *byte == 0x1b)
                .unwrap_or(self.pending.len());
            let plain = self.pending.drain(..stop.max(1)).collect();
            events.push(ControlEvent::Input(plain));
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

struct RotatingLog {
    dir: PathBuf,
    config: LogConfig,
    generation: usize,
    size: usize,
    file: File,
}

impl RotatingLog {
    fn from_env(dir: &Path) -> Result<Self, String> {
        Self::open(dir, LogConfig::from_env()?)
    }

    fn open(dir: &Path, config: LogConfig) -> Result<Self, String> {
        let generation = find_current_log_generation(dir, config.generations)?;
        let (file, size) = open_log_generation(dir, config.generations, generation, true)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            config,
            generation,
            size,
            file,
        })
    }

    fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.size.saturating_add(bytes.len()) > self.config.max_size {
            self.generation = next_generation(self.generation, self.config.generations);
            (self.file, self.size) =
                open_log_generation(&self.dir, self.config.generations, self.generation, false)?;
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
) -> Result<(File, usize), String> {
    let hole = dir.join(format!(
        "erlang.log.{}",
        next_generation(generation, generations)
    ));
    let _ = std::fs::remove_file(hole);

    let path = dir.join(format!("erlang.log.{generation}"));
    let mut options = OpenOptions::new();
    options.create(true).write(true).mode(0o664);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let mut size = if append {
        file.metadata()
            .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?
            .len()
            .try_into()
            .unwrap_or(usize::MAX)
    } else {
        0
    };
    const HEADER: &[u8] = b"\n=====\n===== LOGGING STARTED by DREAM\n=====\n";
    file.write_all(HEADER)
        .and_then(|()| file.flush())
        .map_err(|error| format!("cannot initialize {}: {error}", path.display()))?;
    size = size.saturating_add(HEADER.len());
    Ok((file, size))
}

fn next_generation(current: usize, generations: usize) -> usize {
    if current >= generations {
        1
    } else {
        current + 1
    }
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
    input: OwnedFd,
    output: Option<OwnedFd>,
    pipe_read_path: PathBuf,
    pipe_write_path: PathBuf,
    log: RotatingLog,
    status_log: File,
    control: PipeControl,
    attached: bool,
    output_pending: Vec<u8>,
    output_offset: usize,
}

impl Supervisor {
    fn start(args: &InternalArgs) -> Result<Self, String> {
        std::fs::create_dir_all(&args.pipe_dir)
            .map_err(|error| format!("cannot create {}: {error}", args.pipe_dir.display()))?;
        std::fs::create_dir_all(&args.log_dir)
            .map_err(|error| format!("cannot create {}: {error}", args.log_dir.display()))?;

        // Validate and open logging before acquiring a controlling terminal.
        // Otherwise an early startup error can close the PTY and deliver
        // SIGHUP before the supervisor reports the useful diagnostic.
        let log = RotatingLog::from_env(&args.log_dir)?;

        let (pipe_read_path, pipe_write_path) = create_pipe_pair(&args.pipe_dir)?;
        let mut cleanup = PipeCleanup::new(pipe_read_path.clone(), pipe_write_path.clone());

        // Open the client-to-server FIFO read/write so its read side remains
        // pollable while no client is attached. Clients still open the normal
        // write-only end and retain the OTP `to_erl` contract.
        let input = open(
            &pipe_write_path,
            OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| format!("cannot open {}: {error}", pipe_write_path.display()))?;

        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)
            .map_err(|error| format!("cannot allocate PTY: {error}"))?;
        grantpt(&master).map_err(|error| format!("cannot grant PTY: {error}"))?;
        unlockpt(&master).map_err(|error| format!("cannot unlock PTY: {error}"))?;
        let slave_name = ptsname(&master, Vec::new())
            .map_err(|error| format!("cannot resolve PTY slave: {error}"))?;
        let slave = open(&slave_name, OFlags::RDWR, Mode::empty()).map_err(|error| {
            format!(
                "cannot open PTY slave {}: {error}",
                slave_name.to_string_lossy()
            )
        })?;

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
        let mut command = Command::new(executable);
        command
            // Re-enter through argv[0] compatibility dispatch. This works for
            // generated DREAM CLIs and for custom Rust applications that only
            // mix in `dispatch_compat_tool_with_bundle`.
            .arg0(&args.tool)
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

        cleanup.disarm();
        Ok(Self {
            child,
            child_pid,
            master,
            input,
            output: None,
            pipe_read_path,
            pipe_write_path,
            log,
            status_log,
            control: PipeControl::new(),
            attached: false,
            output_pending: Vec::new(),
            output_offset: 0,
        })
    }

    fn drive(&mut self) -> Result<(), String> {
        let mut buffer = [0_u8; 8192];
        loop {
            if self.output.is_none() {
                self.output = open(
                    &self.pipe_read_path,
                    OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .ok();
            }
            self.flush_output();

            let (master_ready, input_ready) = {
                let mut fds = [
                    PollFd::new(
                        &self.master,
                        PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
                    ),
                    PollFd::new(&self.input, PollFlags::IN | PollFlags::HUP | PollFlags::ERR),
                ];
                match poll(&mut fds, Some(&POLL_INTERVAL)) {
                    Ok(_) => {}
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(format!("pipe poll failed: {error}")),
                }
                (fds[0].revents(), fds[1].revents())
            };

            if master_ready.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR) {
                match rustix::io::read(&self.master, &mut buffer) {
                    Ok(0) => break,
                    Ok(count) => self.forward_output(&buffer[..count])?,
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                    Err(rustix::io::Errno::IO) if master_ready.contains(PollFlags::HUP) => break,
                    Err(error) => return Err(format!("PTY read failed: {error}")),
                }
            }

            if input_ready.contains(PollFlags::IN) {
                match rustix::io::read(&self.input, &mut buffer) {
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
                // Drain any bytes already waiting on the PTY before removing
                // the FIFO pair.
                while let Ok(count) = rustix::io::read(&self.master, &mut buffer) {
                    if count == 0 {
                        break;
                    }
                    self.forward_output(&buffer[..count])?;
                }
                break;
            }
        }
        let _ = self.child.wait();
        Ok(())
    }

    fn forward_output(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.log.write_chunk(bytes)?;
        if self.attached {
            if self.output_offset > 0 {
                self.output_pending.drain(..self.output_offset);
                self.output_offset = 0;
            }
            self.output_pending.extend_from_slice(bytes);
            if self.output_pending.len() > MAX_CLIENT_BACKLOG {
                let _ = writeln!(
                    self.status_log,
                    "detaching pipe client after {} bytes of unread output",
                    self.output_pending.len()
                );
                self.detach_client();
            } else {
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
        for event in self.control.push(bytes) {
            match event {
                ControlEvent::Attach => self.attach_client()?,
                ControlEvent::Frame(payload) => self.apply_control(&payload),
                ControlEvent::Input(plain) => self.forward_input(&plain)?,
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
        Ok(())
    }

    fn attach_client(&mut self) -> Result<(), String> {
        self.attached = true;
        if self.output.is_none() {
            self.output = open(
                &self.pipe_read_path,
                OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .ok();
        }
        if self.output.is_none() {
            return Err("to_erl requested a session without opening its output pipe".into());
        }
        self.output_pending.clear();
        self.output_offset = 0;
        self.output_pending.extend_from_slice(b"[run_erl v1-0]\n");
        self.flush_output();
        Ok(())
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
        let _ = rustix::termios::tcsetwinsize(
            &self.master,
            rustix::termios::Winsize {
                ws_row,
                ws_col,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        );
    }

    fn forward_input(&mut self, bytes: &[u8]) -> Result<(), String> {
        for segment in bytes.split_inclusive(|byte| *byte == 0x03) {
            if segment.last() == Some(&0x03) {
                if segment.len() > 1 {
                    write_all(&self.master, &segment[..segment.len() - 1])?;
                }
                let _ = kill_process(self.child_pid, Signal::INT);
            } else if !segment.is_empty() {
                write_all(&self.master, segment)?;
            }
        }
        Ok(())
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = std::fs::remove_file(&self.pipe_read_path);
        let _ = std::fs::remove_file(&self.pipe_write_path);
    }
}

fn append_log(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o664)
        .open(path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))
}

fn create_pipe_pair(pipe_dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    for number in 1..=1000 {
        let read = pipe_dir.join(format!("erlang.pipe.{number}.r"));
        let write = pipe_dir.join(format!("erlang.pipe.{number}.w"));
        if read.exists() || write.exists() {
            continue;
        }
        match mkfifoat(CWD, &read, Mode::RUSR | Mode::WUSR) {
            Ok(()) => {}
            Err(rustix::io::Errno::EXIST) => continue,
            Err(error) => return Err(format!("cannot create {}: {error}", read.display())),
        }
        if let Err(error) = mkfifoat(CWD, &write, Mode::RUSR | Mode::WUSR) {
            let _ = std::fs::remove_file(&read);
            if error == rustix::io::Errno::EXIST {
                continue;
            }
            return Err(format!("cannot create {}: {error}", write.display()));
        }
        return Ok((read, write));
    }
    Err(format!(
        "cannot allocate a FIFO pair under {}",
        pipe_dir.display()
    ))
}

struct PipeCleanup {
    read: PathBuf,
    write: PathBuf,
    armed: bool,
}

impl PipeCleanup {
    fn new(read: PathBuf, write: PathBuf) -> Self {
        Self {
            read,
            write,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PipeCleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.read);
            let _ = std::fs::remove_file(&self.write);
        }
    }
}

fn write_all(fd: &OwnedFd, mut bytes: &[u8]) -> Result<(), String> {
    while !bytes.is_empty() {
        match rustix::io::write(fd, bytes) {
            Ok(0) => return Err("PTY write returned zero bytes".to_string()),
            Ok(count) => bytes = &bytes[count..],
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(format!("PTY write failed: {error}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn control_parser_bounds_unterminated_frames_and_requires_reattach() {
        let mut control = PipeControl::new();
        let mut frame = b"\x1b_".to_vec();
        frame.resize(MAX_CONTROL_FRAME, b'x');

        assert!(control.push(&frame).is_empty());
        assert_eq!(control.pending.len(), MAX_CONTROL_FRAME);
        assert_eq!(control.push(b"x"), vec![ControlEvent::Overflow]);
        assert!(control.pending.is_empty());

        assert!(control.push(b"System.halt(0)\n").is_empty());
        assert_eq!(control.push(b"\x1b"), Vec::<ControlEvent>::new());
        assert_eq!(control.push(b"l"), vec![ControlEvent::Attach]);
    }

    #[test]
    fn control_parser_accepts_fragmented_frames_within_the_bound() {
        let mut control = PipeControl::new();

        assert!(control.push(b"\x1b_winsize=80,").is_empty());
        assert_eq!(
            control.push(b"24\x1b\\hello"),
            vec![
                ControlEvent::Frame(b"winsize=80,24".to_vec()),
                ControlEvent::Input(b"hello".to_vec()),
            ]
        );
    }

    #[test]
    fn log_configuration_matches_otp_defaults_and_bounds() {
        assert_eq!(
            LogConfig::from_lookup(|_| None).unwrap(),
            LogConfig {
                generations: DEFAULT_LOG_GENERATIONS,
                max_size: DEFAULT_LOG_MAX_SIZE,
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
}
