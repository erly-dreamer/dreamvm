//! Run the embedded Erlang and Elixir toolchain from an application executable.
//!
//! Mix, `peer`, and the other BEAM tools start `mix`, `erl`, `elixir`, and
//! their siblings as child processes. In an application that embeds DREAM,
//! those names run the application's own executable again, so `main` hands
//! such runs to [`dispatch`] before doing anything else. [`mix`] and
//! [`compile_mix_project`] run Mix the same way, as a child process of the
//! application.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};

use dreamvm_host_runtime::config::MixBuild;

use crate::RuntimeBundleProvider;

/// Run the Erlang or Elixir tool this process was started as.
///
/// Call this first in `main`. When the executable was started under a tool
/// name such as `mix`, `erl`, or `elixir` (as Mix, `peer`, and other tools do
/// through the child `PATH`), this runs that tool with the runtime compiled
/// into the executable and returns its exit code. Any other program name
/// returns `None` without reading the remaining arguments or building a
/// runtime bundle, so the application's own command line is untouched.
#[must_use]
pub fn dispatch() -> Option<ExitCode> {
    let mut provider = RuntimeBundleProvider::LazyDefault(None);
    let exit = crate::dispatch_program(&mut provider)?;
    dreamvm_bif_stdlib::prim_tty::force_restore_tty();
    Some(exit)
}

/// Start Mix from this executable in `project_dir`, building into `build`.
///
/// The command runs the current executable under the program name `mix`, so
/// [`dispatch`] in the child's `main` runs Mix with the runtime compiled into
/// the executable. It runs in `project_dir` with `MIX_ENV` set to `build.env`
/// and `DREAMVM_CONFIG` removed. When `build.build_path` is `Some(...)`, it
/// sets `MIX_BUILD_PATH` to that path (resolved against `project_dir` and made
/// absolute); when `None`, it leaves `MIX_BUILD_ROOT` and any project
/// `:build_path` untouched while clearing any inherited `MIX_BUILD_PATH`. Add
/// the task and its arguments, then run it.
///
/// # Errors
///
/// Returns [`MixError::CurrentExecutable`] when the operating system does not
/// report the running executable.
#[cfg(unix)]
pub fn mix(project_dir: &Path, build: &MixBuild) -> Result<Command, MixError> {
    mix_command(project_dir, build, None)
}

/// Compile the Mix project in `project_dir` into `build`.
///
/// Runs `mix compile` through [`mix`], without running `deps.get`. Callers
/// that need to fetch dependencies first can run `mix(project_dir, build)` with
/// `["deps.get"]`.
///
/// # Errors
///
/// Returns [`MixError`] when Mix cannot be started or `mix compile` fails;
/// with [`MixOutput::Capture`] a failure carries the task's combined output.
#[cfg(unix)]
pub fn compile_mix_project(
    project_dir: &Path,
    build: &MixBuild,
    output: MixOutput,
) -> Result<(), MixError> {
    compile_with_command(mix_command(project_dir, build, None)?, project_dir, output)
}

/// Where a Mix task's output goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MixOutput {
    /// The task writes to this process's standard output and error.
    Inherit,
    /// The last 64 KiB of combined standard output and error is returned in
    /// [`MixError::Failed`] when the task fails. Standard input
    /// is empty, so a task that asks a question gets "no". The run ends when
    /// every process the task started has closed its output, so a task that
    /// leaves a background program running keeps it waiting.
    Capture,
}

/// Why a Mix task could not run or did not succeed.
#[derive(Debug, thiserror::Error)]
pub enum MixError {
    /// The operating system did not report the running executable.
    #[error("cannot locate this executable to run Mix: {source}")]
    CurrentExecutable {
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// Starting or waiting for Mix failed with an operating-system error.
    #[error("failed to run `mix {task}` in {}: {source}", dir.display())]
    Io {
        /// The Mix task and arguments that failed to start or finish.
        task: String,
        /// The Mix project directory.
        dir: PathBuf,
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// Mix ran and exited with a non-zero status.
    #[error("{}", format_mix_failure(task, dir, status, output.as_deref()))]
    Failed {
        /// The Mix task and arguments that failed.
        task: String,
        /// The Mix project directory.
        dir: PathBuf,
        /// The exit status reported by Mix.
        status: ExitStatus,
        /// Combined standard output and error when run with [`MixOutput::Capture`].
        output: Option<String>,
    },
}

fn format_mix_failure(task: &str, dir: &Path, status: &ExitStatus, output: Option<&str>) -> String {
    let base = format!("`mix {task}` failed in {} ({status})", dir.display());
    match output.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => format!("{base}:\n{text}"),
        None => base,
    }
}

/// Internal builder shared by [`mix`] and `dreamvm-cli`, allowing an explicit
/// `tool` executable override when `dreamvm.toml` names one.
///
/// # Errors
///
/// Returns [`MixError::CurrentExecutable`] when `tool` is `None` and the
/// current executable path cannot be queried.
#[doc(hidden)]
pub fn mix_command(
    project_dir: &Path,
    build: &MixBuild,
    tool: Option<&Path>,
) -> Result<Command, MixError> {
    let mut command = match tool {
        Some(path) => Command::new(path),
        None => self_mix_command()?,
    };
    command
        .current_dir(project_dir)
        .env("MIX_ENV", &build.env)
        // The `dreamvm` configuration of whoever started Mix is not Mix's.
        .env_remove("DREAMVM_CONFIG");
    match &build.build_path {
        Some(build_path) => {
            let dir = project_dir.join(build_path);
            let abs = std::path::absolute(&dir).unwrap_or(dir);
            command.env("MIX_BUILD_PATH", abs);
        }
        None => {
            // Do not set MIX_BUILD_PATH when build_path is None so Mix honors
            // MIX_BUILD_ROOT and any project :build_path in mix.exs.
            command.env_remove("MIX_BUILD_PATH");
        }
    }
    Ok(command)
}

/// [`compile_mix_project`] with a `command` from [`mix_command`].
///
/// # Errors
///
/// As [`compile_mix_project`].
#[doc(hidden)]
pub fn compile_with_command(
    mut command: Command,
    project_dir: &Path,
    output: MixOutput,
) -> Result<(), MixError> {
    command.arg("compile");
    run_mix_task(command, "compile", project_dir, output)
}

/// Run an already-configured Mix `command` for `task` in `dir`.
///
/// # Errors
///
/// Returns [`MixError::Io`] or [`MixError::Failed`] on failure.
#[doc(hidden)]
pub fn run_mix_task(
    mut command: Command,
    task: &str,
    dir: &Path,
    output: MixOutput,
) -> Result<(), MixError> {
    let io_error = |source| MixError::Io {
        task: task.to_owned(),
        dir: dir.to_owned(),
        source,
    };
    let (status, captured) = match output {
        MixOutput::Inherit => (command.status().map_err(io_error)?, None),
        MixOutput::Capture => {
            let (mut reader, writer) = std::io::pipe().map_err(io_error)?;
            let stderr = writer.try_clone().map_err(io_error)?;
            command.stdin(Stdio::null()).stdout(writer).stderr(stderr);
            let mut child = command.spawn().map_err(io_error)?;
            // The command still holds the pipe's write ends; close them so
            // reading ends when Mix and the programs it started exit.
            drop(command);
            let tail = read_mix_output_tail(&mut reader);
            let status = child.wait().map_err(io_error)?;
            let (mut bytes, truncated) = tail.map_err(io_error)?;
            let captured = (!status.success()).then(|| {
                let text = String::from_utf8_lossy(bytes.make_contiguous());
                if truncated {
                    format!("[earlier Mix output omitted]\n{text}")
                } else {
                    text.into_owned()
                }
            });
            (status, captured)
        }
    };
    if status.success() {
        Ok(())
    } else {
        Err(MixError::Failed {
            task: task.to_owned(),
            dir: dir.to_owned(),
            status,
            output: captured,
        })
    }
}

fn read_mix_output_tail(
    reader: &mut impl std::io::Read,
) -> std::io::Result<(std::collections::VecDeque<u8>, bool)> {
    const LIMIT: usize = 64 * 1024;
    let mut buffer = [0; 8 * 1024];
    let mut tail = std::collections::VecDeque::<u8>::new();
    let mut truncated = false;
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => return Ok((tail, truncated)),
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let excess = (tail.len() + read).saturating_sub(LIMIT);
        if excess != 0 {
            tail.drain(..excess);
            truncated = true;
        }
        tail.extend(&buffer[..read]);
    }
}

/// This executable, started as Mix.
fn self_mix_command() -> Result<Command, MixError> {
    let executable =
        std::env::current_exe().map_err(|source| MixError::CurrentExecutable { source })?;
    let mut command = Command::new(executable);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::arg0(&mut command, "mix");
    // Without a program name to select Mix, the `dreamvm` command line's own
    // `mix` subcommand runs it.
    #[cfg(not(unix))]
    command.arg("mix");
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_name_that_is_not_a_tool_builds_no_bundle() {
        // The test harness's own name is neither a tool nor a reserved name.
        let mut provider = RuntimeBundleProvider::LazyDefault(None);
        assert!(crate::dispatch_program(&mut provider).is_none());
        assert!(matches!(provider, RuntimeBundleProvider::LazyDefault(None)));
    }

    #[test]
    fn mix_command_only_sets_mix_build_path_when_explicitly_provided() {
        let env_of = |command: &Command, key: &str| {
            command
                .get_envs()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.map(PathBuf::from))
        };
        let project = Path::new("relative/project");
        let tool = Some(Path::new("mix"));

        // When build_path is None, MIX_BUILD_PATH is cleared (not synthesized)
        // so MIX_BUILD_ROOT and project :build_path remain effective.
        let default_build = MixBuild::new("test");
        let command = mix_command(project, &default_build, tool).unwrap();
        assert_eq!(env_of(&command, "MIX_BUILD_PATH"), Some(None));
        assert_eq!(
            env_of(&command, "MIX_ENV"),
            Some(Some(PathBuf::from("test")))
        );
        assert_eq!(env_of(&command, "DREAMVM_CONFIG"), Some(None));
        assert_eq!(command.get_current_dir(), Some(project));

        // When build_path is Some(...), MIX_BUILD_PATH is set to its absolute path.
        let explicit_build = MixBuild {
            env: "prod".to_owned(),
            build_path: Some(PathBuf::from("../shared_build")),
        };
        let command = mix_command(project, &explicit_build, tool).unwrap();
        let build_dir = env_of(&command, "MIX_BUILD_PATH")
            .flatten()
            .expect("MIX_BUILD_PATH");
        assert!(build_dir.is_absolute());
        assert!(build_dir.ends_with("relative/project/../shared_build"));
        assert_eq!(
            build_dir.join("lib"),
            std::path::absolute(explicit_build.lib_dir(project)).unwrap()
        );
    }
}
