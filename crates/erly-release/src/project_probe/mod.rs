//! Capture authoritative dependency trees from BEAM build tools.
//!
//! Shells out to `mix deps.tree`, `rebar3 tree`, and
//! `gleam deps tree` / `gleam deps list` and parses their output into
//! typed [`DepTree`] values. Each tool also has a pure parser that takes
//! already-captured text, so recorded output can be parsed without the
//! toolchain installed.
//!
//! ## Quick start
//!
//! Parse a captured `mix deps.tree` dump with no toolchain required:
//!
//! ```
//! use erly_release::project_probe::parse_mix_deps_tree;
//!
//! let text = "my_app\n|-- jason ~> 1.4 (Hex package)\n`-- plug ~> 1.16 (Hex package)\n";
//! let tree = parse_mix_deps_tree(text).unwrap();
//! assert_eq!(tree.roots[0].children.len(), 2);
//! ```
//!
//! Run the tool against a live project:
//!
//! ```no_run
//! use std::path::Path;
//! use erly_release::project_probe::mix_deps_tree;
//!
//! let tree = mix_deps_tree(Path::new("/path/to/my_mix_project")).unwrap();
//! println!("root: {}", tree.roots[0].name);
//! ```
//!
//! ## Background
//!
//! BEAM projects use one of three build tools: Mix (Elixir), rebar3
//! (Erlang), or gleam (Gleam). Each can print its resolved dependency
//! tree to stdout. Rather than re-implement dependency resolution in
//! Rust (each tool has its own lockfile format, override rules, and
//! source-tag grammar), this module asks the tool itself to resolve and
//! then parses what it prints.
//!
//! If you are coming from Rust and have not worked with BEAM build
//! tools: Mix, rebar3, and gleam are the Cargo equivalents for their
//! respective languages, and their `deps.tree` / `tree` commands play
//! the same role as `cargo tree`.
//!
//! ## Main entry points
//!
//! - [`probe_deps`] - dispatch on an `crate::project::Project` value,
//!   picking the right tool from its detected build tool.
//! - [`mix_deps_tree`] / [`parse_mix_deps_tree`] - subprocess wrapper
//!   and pure parser for `mix deps.tree --format=plain`.
//! - [`rebar3_tree`] / [`parse_rebar3_tree`] - subprocess wrapper and
//!   pure parser for `rebar3 tree`.
//! - [`gleam_deps_tree`] / [`gleam_deps_list`] and their `parse_*`
//!   siblings - subprocess wrappers and parsers for gleam's
//!   `deps tree` and `deps list`.
//! - [`DepTree`] / [`DepNode`] - the typed tree every parser returns.
//! - [`ProbeError`] / [`ParseError`] - typed errors for subprocess and
//!   parse failures.
//!
//! ## Related modules
//!
//! - [`crate::project`] - filesystem-only project discovery (which tool,
//!   which root, which source files). This module adds the subprocess
//!   layer: given a [`Project`] from [`crate::project::detect`], call
//!   [`probe_deps`] to get its dependency tree.
//!
//! ## Runtime stance and limitations
//!
//! The subprocess wrappers are blocking (`std::process::Command`); no
//! async runtime. Each waits for the tool to exit and keeps its whole
//! output in memory, with no timeout; a caller that needs a deadline runs
//! the tool itself and hands the captured text to the pure parser. The
//! pure parsers are standalone and need no I/O. The relevant build tool
//! must be on `PATH` for the subprocess wrappers. Mix and rebar3 run with
//! `-kernel standard_io_encoding unicode` appended to `ERL_FLAGS`, so their
//! output is UTF-8 under any locale (including `LC_ALL=C`). A successful run
//! whose stdout is still not valid UTF-8 is reported as
//! [`ProbeError::Parse`].
//!
//! Version reporting differs per tool: Mix reports the requirement from
//! `mix.exs` (e.g. `~> 1.4`), not the locked version; rebar3 and gleam
//! report the resolved pinned version.

use std::path::Path;
use std::process::Command;

pub mod error;
pub mod types;

mod gleam;
mod latin1_escape;
mod mix;
mod probe;
mod rebar3;
mod scm_url;

// Public re-exports: types.
pub use types::{DepNode, DepTree, ResolvedDep, SourceTag, ToolKind, VersionSpec};

// Public re-exports: error types.
pub use error::{ParseError, ProbeError};

// Public re-export: the project description `probe_deps` takes.
pub use crate::project::Project;

// Public re-exports: subprocess wrappers.
pub use gleam::{gleam_deps_list, gleam_deps_tree};
pub use mix::mix_deps_tree;
pub use probe::probe_deps;
pub use rebar3::{rebar3_tree, rebar3_tree_verbose};

// Public re-exports: pure parsers.
pub use gleam::{parse_gleam_deps_list, parse_gleam_deps_tree};
pub use mix::parse_mix_deps_tree;
pub use rebar3::parse_rebar3_tree;

/// Run a build-tool `command` in `root` and return its stdout as text.
///
/// Mix and rebar3 run on the Erlang VM, which writes standard output in the
/// locale's encoding (Latin-1 under `LC_ALL=C`). Those children get
/// `-kernel standard_io_encoding unicode` appended to any `ERL_FLAGS` the
/// caller set, so their output is UTF-8 whatever the locale. The parsers
/// read names, versions, and paths out of the text, so stdout that is still
/// not UTF-8 is a parse error at its line rather than replacement text.
fn run_tool(tool: ToolKind, mut command: Command, root: &Path) -> Result<String, ProbeError> {
    if matches!(tool, ToolKind::Mix | ToolKind::Rebar3) {
        let mut flags = std::env::var_os("ERL_FLAGS").unwrap_or_default();
        if !flags.is_empty() {
            flags.push(" ");
        }
        flags.push("-kernel standard_io_encoding unicode");
        command.env("ERL_FLAGS", flags);
    }
    let output = command
        .current_dir(root)
        .output()
        .map_err(|source| ProbeError::Spawn { tool, source })?;

    if !output.status.success() {
        return Err(ProbeError::NonZeroExit {
            tool,
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    decode_stdout(tool, output.stdout)
}

fn decode_stdout(tool: ToolKind, stdout: Vec<u8>) -> Result<String, ProbeError> {
    String::from_utf8(stdout).map_err(|e| {
        let valid = &e.as_bytes()[..e.utf8_error().valid_up_to()];
        ProbeError::Parse {
            tool,
            line: 1 + valid.iter().filter(|&&b| b == b'\n').count(),
            detail: "output is not valid UTF-8".into(),
        }
    })
}

/// One output line a tree parser reads, with its 1-based number in the
/// tool's output so parse errors point at the line the tool printed.
#[derive(Clone, Copy)]
struct Line<'a> {
    number: usize,
    text: &'a str,
}

/// The `lines` that `keep` accepts, numbered by their position among all
/// `lines` rather than among the kept ones.
fn numbered_lines<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    keep: impl Fn(&str) -> bool,
) -> Vec<Line<'a>> {
    lines
        .into_iter()
        .enumerate()
        .filter(|(_, text)| keep(text))
        .map(|(index, text)| Line {
            number: index + 1,
            text,
        })
        .collect()
}

/// Strip ANSI sequences and decode `\x{NNNN}` escapes one physical line at
/// a time, so a decoded escape such as `\x{000A}` never shifts the line
/// numbers of the rows after it.
fn clean_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| latin1_escape::decode_latin1_escapes(&rebar3::strip_ansi(line)))
        .collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Whether `tool` runs on this machine; tests that drive a real build
    /// tool skip without it. The probe runs through the bounded
    /// subprocess owner so a hung tool (and the processes it starts)
    /// cannot hang the suite; a tool that cannot be spawned is the skip
    /// answer, not a failure.
    #[cfg(unix)]
    pub(crate) fn tool_available(tool: &str) -> bool {
        let mut cmd = Command::new(tool);
        cmd.arg("--version");
        let Ok(child) = dreamvm_test_toolchain::try_spawn_bounded(&mut cmd) else {
            return false;
        };
        let deadline = std::time::Duration::from_secs(30);
        let run = child.wait(deadline);
        if run.timed_out {
            eprintln!("{tool} --version did not exit within 30s; treating as unavailable");
        }
        run.status.success()
    }

    #[test]
    fn non_utf8_stdout_is_a_parse_error_at_its_line() {
        let err = decode_stdout(ToolKind::Mix, b"my_app\n|-- bad\xff\n".to_vec()).unwrap_err();
        assert!(
            matches!(
                err,
                ProbeError::Parse {
                    tool: ToolKind::Mix,
                    line: 2,
                    ..
                }
            ),
            "got {err:?}"
        );
    }
}
