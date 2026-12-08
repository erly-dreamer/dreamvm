//! Producer command execution.
//!
//! Spawns a producer in its own process group, enforces its deadline, and
//! captures a bounded head and tail of each output stream.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use super::supervisor::{PRODUCER_PID_PATH_ENV, PRODUCER_STATUS_PATH_ENV, PRODUCER_SUPERVISOR_ENV};
use super::{
    BuildError, MixProducerWorkspace, ProducerPackageCache, ProducerPackageManager, ResolvedMixTool,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProducerCommand {
    pub(super) program: PathBuf,
    pub(super) args: Vec<std::ffi::OsString>,
    pub(super) current_dir: PathBuf,
    pub(super) env: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    pub(super) env_remove: Vec<std::ffi::OsString>,
}

pub(super) const PRODUCER_OUTPUT_LIMIT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub(super) struct ProducerExecution {
    pub(super) timeout: Duration,
    pub(super) output_limit: usize,
}

impl ProducerExecution {
    pub(super) fn new(timeout: Duration, output_limit: usize) -> Self {
        Self {
            timeout,
            output_limit,
        }
    }

    pub(super) fn from_timeout_seconds(timeout_seconds: u64) -> Self {
        Self::new(
            Duration::from_secs(timeout_seconds),
            PRODUCER_OUTPUT_LIMIT_BYTES,
        )
    }
}

#[derive(Debug)]
pub(super) struct ProducerOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: CapturedStream,
    pub(super) stderr: CapturedStream,
}

#[cfg(unix)]
struct ProducerStatusChannel {
    _directory: tempfile::TempDir,
    status_path: PathBuf,
    pid_path: PathBuf,
}

struct SpawnedProducer {
    child: std::process::Child,
    #[cfg(unix)]
    process_group: rustix::process::Pid,
    #[cfg(unix)]
    liveness: Option<std::process::ChildStdin>,
    #[cfg(unix)]
    status_channel: Option<ProducerStatusChannel>,
}

impl SpawnedProducer {
    fn reported_status(&self, supervisor_status: ExitStatus) -> Result<ExitStatus, BuildError> {
        #[cfg(unix)]
        if let Some(channel) = &self.status_channel {
            use std::os::unix::process::ExitStatusExt as _;

            let raw = match std::fs::read_to_string(&channel.status_path) {
                Ok(raw) => raw,
                // A supervisor which could not start or wait for the real
                // producer has no child status to publish. Its own status and
                // captured diagnostic are authoritative in that case.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(supervisor_status);
                }
                Err(error) => {
                    return Err(BuildError::BadProducer(format!(
                        "cannot read the producer status from {}: {error}",
                        channel.status_path.display()
                    )));
                }
            };
            let raw = raw.trim().parse::<i32>().map_err(|error| {
                BuildError::BadProducer(format!(
                    "the producer supervisor wrote an invalid status to {}: {error}",
                    channel.status_path.display()
                ))
            })?;
            return Ok(ExitStatus::from_raw(raw));
        }

        Ok(supervisor_status)
    }
}

#[derive(Debug)]
pub(super) struct CapturedStream {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    head_limit: usize,
    tail_limit: usize,
    total_bytes: u64,
}

impl CapturedStream {
    pub(super) fn new(limit: usize) -> Self {
        let head_limit = limit / 2;
        Self {
            head: Vec::with_capacity(head_limit),
            tail: VecDeque::with_capacity(limit - head_limit),
            head_limit,
            tail_limit: limit - head_limit,
            total_bytes: 0,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(bytes.len() as u64);
        let head_bytes = (self.head_limit - self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..head_bytes]);
        if self.tail_limit == 0 {
            return;
        }
        for byte in &bytes[head_bytes..] {
            if self.tail.len() == self.tail_limit {
                self.tail.pop_front();
            }
            self.tail.push_back(*byte);
        }
    }

    pub(super) fn retained_len(&self) -> usize {
        self.head.len() + self.tail.len()
    }

    pub(super) fn omitted_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.retained_len() as u64)
    }

    pub(super) fn rendered(&self, stream: &str) -> Vec<u8> {
        let omitted = self.omitted_bytes();
        let mut rendered = Vec::with_capacity(self.retained_len() + 160);
        rendered.extend_from_slice(&self.head);
        if omitted > 0 {
            rendered.extend_from_slice(
                format!(
                    "\n[... {stream} truncated: {omitted} bytes omitted; {}-byte capture limit keeps the beginning and end ...]\n",
                    self.head_limit + self.tail_limit
                )
                .as_bytes(),
            );
        }
        rendered.extend(self.tail.iter().copied());
        rendered
    }
}

impl ProducerCommand {
    pub(super) fn mix(
        tool: &ResolvedMixTool,
        project: &Path,
        workspace: &MixProducerWorkspace,
        args: &[&str],
    ) -> Self {
        let mut command_args = tool.prefix_args.clone();
        command_args.extend(args.iter().map(std::ffi::OsString::from));
        // The assembled executable links the Rust crates, so Mix must not
        // build them for loading, and crates another project loads stay out.
        let receipt = crate::mix_cmd::child_receipt(project, &workspace.mix_env, &[], None);
        let receipt = receipt
            .ok()
            .flatten()
            .map(|receipt| (crate::mix_cmd::RECEIPT_ENV.into(), receipt));
        // Nor does Mix load the companion modules of an enclosing `dreamvm`.
        let aflags = std::env::var_os("ERL_AFLAGS").map(|_| {
            let user = crate::mix_cmd::user_aflags().unwrap_or_default();
            ("ERL_AFLAGS".into(), user)
        });
        Self {
            program: tool.program.clone(),
            args: command_args,
            current_dir: project.to_path_buf(),
            env: [
                (
                    std::ffi::OsString::from("MIX_ENV"),
                    std::ffi::OsString::from(&workspace.mix_env),
                ),
                (
                    std::ffi::OsString::from("MIX_BUILD_PATH"),
                    workspace.build_path.as_os_str().to_owned(),
                ),
                (
                    std::ffi::OsString::from("MIX_DEPS_PATH"),
                    workspace.deps_path.as_os_str().to_owned(),
                ),
            ]
            .into_iter()
            .chain(receipt)
            .chain(aflags)
            .collect(),
            env_remove: ["MIX_BUILD_ROOT", crate::project::PRELOAD_CDYLIBS_ENV]
                .map(std::ffi::OsString::from)
                .to_vec(),
        }
    }

    pub(super) fn rebar3(program: PathBuf, project: &Path, profile: &str) -> Self {
        let args = if profile == "default" {
            ["compile"].into_iter().map(Into::into).collect()
        } else {
            ["as", profile, "compile"]
                .into_iter()
                .map(Into::into)
                .collect()
        };
        Self {
            program,
            args,
            current_dir: project.to_path_buf(),
            env: Default::default(),
            env_remove: vec![std::ffi::OsString::from("REBAR_BASE_DIR")],
        }
    }

    pub(super) fn gleam(program: PathBuf, project: &Path) -> Self {
        Self {
            program,
            args: ["export", "erlang-shipment"]
                .into_iter()
                .map(Into::into)
                .collect(),
            current_dir: project.to_path_buf(),
            env: Default::default(),
            env_remove: Vec::new(),
        }
    }

    pub(super) fn with_companion_ebin(mut self, ebin: Option<&Path>) -> Self {
        if let Some(ebin) = ebin {
            let generated = crate::project::companion_erl_aflags(ebin);
            let aflags = crate::project::join_aflags(&generated, crate::mix_cmd::user_aflags());
            self.env.insert("ERL_AFLAGS".into(), aflags);
        }
        self
    }

    pub(super) fn with_path(mut self, path: &std::ffi::OsStr) -> Self {
        self.env.insert("PATH".into(), path.to_owned());
        self
    }

    pub(super) fn with_package_cache(
        mut self,
        cache: Option<&ProducerPackageCache>,
        manager: ProducerPackageManager,
    ) -> Self {
        if let Some(cache) = cache {
            cache.apply(&mut self, manager);
        }
        self
    }

    pub(super) fn label(&self) -> String {
        render_command(&self.program, &self.args)
    }
}

pub(super) fn render_command(program: &Path, args: &[std::ffi::OsString]) -> String {
    let args = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    if args.is_empty() {
        program.display().to_string()
    } else {
        format!("{} {args}", program.display())
    }
}

pub(super) fn run_producer_command(
    command: &ProducerCommand,
    timeout_seconds: u64,
) -> Result<(), BuildError> {
    let output = execute_producer_command(
        command,
        ProducerExecution::from_timeout_seconds(timeout_seconds),
    )?;
    if output.status.success() {
        std::io::Write::write_all(&mut std::io::stdout(), &output.stdout.rendered("stdout")).ok();
        std::io::Write::write_all(&mut std::io::stderr(), &output.stderr.rendered("stderr")).ok();
        return Ok(());
    }
    Err(producer_command_failure(command, &output))
}

pub(super) fn execute_producer_command(
    command: &ProducerCommand,
    execution: ProducerExecution,
) -> Result<ProducerOutput, BuildError> {
    let mut producer = spawn_producer(command)?;
    let stdout = producer
        .child
        .stdout
        .take()
        .expect("piped producer stdout is available");
    let stderr = producer
        .child
        .stderr
        .take()
        .expect("piped producer stderr is available");
    let stdout_reader = capture_stream(stdout, execution.output_limit);
    let stderr_reader = capture_stream(stderr, execution.output_limit);

    let started = Instant::now();
    let supervisor_status = loop {
        match producer.child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < execution.timeout => {
                let remaining = execution.timeout.saturating_sub(started.elapsed());
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            Ok(None) => {
                let cleanup_error = terminate_producer(&mut producer).err();
                let (stdout, stderr) = finish_captures(stdout_reader, stderr_reader, command)?;
                return Err(producer_command_timeout(
                    command,
                    execution.timeout,
                    &stdout,
                    &stderr,
                    cleanup_error.as_ref(),
                ));
            }
            Err(error) => {
                let _ = terminate_producer(&mut producer);
                let _ = finish_captures(stdout_reader, stderr_reader, command);
                return Err(BuildError::BadProducer(format!(
                    "cannot wait for `{}` in {}: {error}",
                    command.label(),
                    command.current_dir.display()
                )));
            }
        }
    };

    #[cfg(unix)]
    {
        // The direct unit-test path owns the producer group itself. In normal
        // CLI use the supervisor already stopped the nested producer group;
        // this harmlessly makes the supervisor boundary just as strict.
        let _ = rustix::process::kill_process_group(
            producer.process_group,
            rustix::process::Signal::KILL,
        );
    }
    let (stdout, stderr) = finish_captures(stdout_reader, stderr_reader, command)?;
    let status = producer.reported_status(supervisor_status)?;
    Ok(ProducerOutput {
        status,
        stdout,
        stderr,
    })
}

fn spawn_producer(command: &ProducerCommand) -> Result<SpawnedProducer, BuildError> {
    #[cfg(unix)]
    if !cfg!(test) {
        return spawn_supervised_producer(command);
    }

    // A lib-test executable runs Rust's test harness rather than `run()`, so
    // it cannot enter the private supervisor mode. Unit tests keep exercising
    // the direct deadline/group machinery; CLI integration tests exercise the
    // supervisor and its parent-liveness protocol.

    let mut process = std::process::Command::new(&command.program);
    process
        .args(&command.args)
        .current_dir(&command.current_dir)
        .envs(&command.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in &command.env_remove {
        process.env_remove(name);
    }

    // A producer may start compilers or helper VMs. Give the command its own
    // process group so a deadline can clean up the complete build operation,
    // not only the immediate shell or launcher.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }

    let child = process.spawn().map_err(|error| {
        let hint = if error.kind() == std::io::ErrorKind::NotFound {
            "; install the producer tool or set this [[project.beam_projects]] entry's `tool` to an executable"
        } else {
            ""
        };
        BuildError::BadProducer(format!(
            "cannot run `{}` in {}: {error}{hint}",
            command.label(),
            command.current_dir.display()
        ))
    })?;
    Ok(SpawnedProducer {
        #[cfg(unix)]
        process_group: rustix::process::Pid::from_child(&child),
        child,
        #[cfg(unix)]
        liveness: None,
        #[cfg(unix)]
        status_channel: None,
    })
}

#[cfg(unix)]
fn spawn_supervised_producer(command: &ProducerCommand) -> Result<SpawnedProducer, BuildError> {
    use std::os::unix::process::CommandExt as _;

    let executable = std::env::current_exe().map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot locate this executable to supervise `{}`: {error}",
            command.label()
        ))
    })?;
    let directory = tempfile::Builder::new()
        .prefix(".dreamvm-producer-")
        .tempdir()
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot create producer supervision state for `{}`: {error}",
                command.label()
            ))
        })?;
    let status_path = directory.path().join("status");
    let pid_path = directory.path().join("pid");

    let mut process = std::process::Command::new(executable);
    process
        .arg(&command.program)
        .args(&command.args)
        .current_dir(&command.current_dir)
        .envs(&command.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for name in &command.env_remove {
        process.env_remove(name);
    }
    // Apply the private protocol variables last so a producer manifest cannot
    // accidentally shadow or remove the supervisor handshake.
    process
        .env(PRODUCER_SUPERVISOR_ENV, "1")
        .env(PRODUCER_STATUS_PATH_ENV, &status_path)
        .env(PRODUCER_PID_PATH_ENV, &pid_path);

    let mut child = process.spawn().map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot start the producer supervisor for `{}` in {}: {error}",
            command.label(),
            command.current_dir.display()
        ))
    })?;
    let process_group = rustix::process::Pid::from_child(&child);
    let liveness = child
        .stdin
        .take()
        .expect("piped producer-supervisor stdin is available");
    Ok(SpawnedProducer {
        child,
        process_group,
        liveness: Some(liveness),
        status_channel: Some(ProducerStatusChannel {
            _directory: directory,
            status_path,
            pid_path,
        }),
    })
}

fn capture_stream(
    mut reader: impl Read + Send + 'static,
    limit: usize,
) -> std::thread::JoinHandle<std::io::Result<CapturedStream>> {
    std::thread::spawn(move || {
        let mut captured = CapturedStream::new(limit);
        let mut buffer = [0_u8; 8192];
        loop {
            match reader.read(&mut buffer)? {
                0 => return Ok(captured),
                count => captured.push(&buffer[..count]),
            }
        }
    })
}

fn finish_capture(
    reader: std::thread::JoinHandle<std::io::Result<CapturedStream>>,
    command: &ProducerCommand,
    stream: &str,
) -> Result<CapturedStream, BuildError> {
    reader
        .join()
        .map_err(|_| {
            BuildError::BadProducer(format!(
                "the {stream} reader for `{}` panicked",
                command.label()
            ))
        })?
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot read {stream} from `{}`: {error}",
                command.label()
            ))
        })
}

fn finish_captures(
    stdout_reader: std::thread::JoinHandle<std::io::Result<CapturedStream>>,
    stderr_reader: std::thread::JoinHandle<std::io::Result<CapturedStream>>,
    command: &ProducerCommand,
) -> Result<(CapturedStream, CapturedStream), BuildError> {
    // Join both readers before returning either error. The child is already
    // stopped here, so leaving one detached would only obscure a second pipe
    // failure and make cleanup harder to reason about.
    let stdout = finish_capture(stdout_reader, command, "stdout");
    let stderr = finish_capture(stderr_reader, command, "stderr");
    Ok((stdout?, stderr?))
}

fn terminate_producer(producer: &mut SpawnedProducer) -> std::io::Result<()> {
    #[cfg(unix)]
    if producer.liveness.take().is_some() {
        // Closing the liveness pipe asks the supervisor to stop and reap its
        // producer group. Give that normal path a short bounded window before
        // applying the hard fallback below.
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        loop {
            match producer.child.try_wait() {
                Ok(Some(_)) => return Ok(()),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) | Err(_) => break,
            }
        }

        // The supervisor publishes the nested producer group immediately
        // after spawn. This fallback keeps cleanup complete even if the
        // supervisor itself becomes unresponsive after that point.
        if let Some(channel) = &producer.status_channel
            && let Ok(raw) = std::fs::read_to_string(&channel.pid_path)
            && let Ok(raw) = raw.trim().parse::<i32>()
            && let Some(group) = rustix::process::Pid::from_raw(raw)
        {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }

    #[cfg(unix)]
    let group_result =
        rustix::process::kill_process_group(producer.process_group, rustix::process::Signal::KILL);
    let child_result = producer.child.kill();
    #[cfg(unix)]
    if group_result.is_err() && child_result.is_err() {
        return child_result;
    }
    #[cfg(not(unix))]
    child_result?;
    producer.child.wait().map(|_| ())
}

pub(super) fn producer_command_failure(
    command: &ProducerCommand,
    output: &ProducerOutput,
) -> BuildError {
    BuildError::BadProducer(format!(
        "`{}` failed with {}\nstdout:\n{}\nstderr:\n{}",
        command.label(),
        output.status,
        String::from_utf8_lossy(&output.stdout.rendered("stdout")),
        String::from_utf8_lossy(&output.stderr.rendered("stderr"))
    ))
}

pub(super) fn producer_command_timeout(
    command: &ProducerCommand,
    timeout: Duration,
    stdout: &CapturedStream,
    stderr: &CapturedStream,
    cleanup_error: Option<&std::io::Error>,
) -> BuildError {
    let duration = if timeout == Duration::from_secs(1) {
        "1 second".to_string()
    } else if timeout.subsec_nanos() == 0 {
        format!("{} seconds", timeout.as_secs())
    } else {
        format!("{} ms", timeout.as_millis())
    };
    let cleanup = cleanup_error
        .map(|error| format!("\nDREAM could not confirm producer cleanup: {error}"))
        .unwrap_or_default();
    BuildError::BadProducer(format!(
        "`{}` timed out after {duration} in {}{cleanup}\nstdout:\n{}\nstderr:\n{}",
        command.label(),
        command.current_dir.display(),
        String::from_utf8_lossy(&stdout.rendered("stdout")),
        String::from_utf8_lossy(&stderr.rendered("stderr"))
    ))
}
