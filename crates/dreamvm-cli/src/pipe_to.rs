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

struct Supervisor {
    child: Child,
    child_pid: Pid,
    master: OwnedFd,
    input: OwnedFd,
    output: Option<OwnedFd>,
    pipe_read_path: PathBuf,
    pipe_write_path: PathBuf,
    log: File,
    status_log: File,
    control: Vec<u8>,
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

        let log_path = args.log_dir.join("erlang.log.1");
        let mut log = append_log(&log_path)?;
        writeln!(log, "\n=====\n===== LOGGING STARTED by DREAM\n=====")
            .map_err(|error| format!("cannot initialize {}: {error}", log_path.display()))?;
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
            control: Vec::new(),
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
        self.log
            .write_all(bytes)
            .and_then(|()| self.log.flush())
            .map_err(|error| format!("cannot write detached VM log: {error}"))?;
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
    }

    fn accept_input(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.control.extend_from_slice(bytes);
        loop {
            if self.control.starts_with(b"\x1bl") {
                self.control.drain(..2);
                self.attached = true;
                if self.output.is_none() {
                    self.output = open(
                        &self.pipe_read_path,
                        OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .ok();
                }
                if self.output.is_some() {
                    self.output_pending.clear();
                    self.output_offset = 0;
                    self.output_pending.extend_from_slice(b"[run_erl v1-0]\n");
                    self.flush_output();
                } else {
                    return Err("to_erl requested a session without opening its output pipe".into());
                }
                continue;
            }

            if self.control.starts_with(b"\x1b_") {
                let Some(end) = self
                    .control
                    .windows(2)
                    .position(|window| window == b"\x1b\\")
                else {
                    return Ok(());
                };
                let payload = self.control[2..end].to_vec();
                self.control.drain(..end + 2);
                self.apply_control(&payload);
                continue;
            }

            if self.control.is_empty() {
                return Ok(());
            }

            // Keep a possible split escape sequence until the next read.
            if self.control == b"\x1b" {
                return Ok(());
            }
            let stop = self
                .control
                .iter()
                .position(|byte| *byte == 0x1b)
                .unwrap_or(self.control.len());
            let plain = self.control.drain(..stop.max(1)).collect::<Vec<_>>();
            self.forward_input(&plain)?;
            if self.control.is_empty() {
                return Ok(());
            }
        }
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
