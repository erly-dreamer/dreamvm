//! Regex literals in compiled Elixir modules, DREAM's embedded Elixir vs the
//! pinned host Elixir.
//!
//! Elixir compiles a `~r` literal into the module as an exported pattern and
//! calls `re:import/1` on it each time the literal is evaluated. Two things
//! must therefore hold for a module to work: the embedded compiler accepts
//! every pattern PCRE2 accepts, and a module compiled elsewhere, whose
//! exported pattern carries a serialized PCRE2 program, loads and matches the
//! same. The patterns here use branch reset (`(?|...)`), which libraries such
//! as `earmark_parser` rely on.
//!
//! ## Skips when the reference toolchain is unavailable
//!
//! Without the pinned Elixir, the test prints a skip reason and exits cleanly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

const MODULE: &str = r###"
defmodule ReLiteral do
  @heading ~r/\A(\#{1,6})\s+(?|(.*?)\s*#*\s*\z|(.*))/u

  def branch_reset(subject), do: Regex.run(~r/(?|(a)|(b))/, subject)
  def heading(line), do: Regex.run(@heading, line)
  def scan(text), do: Regex.scan(~r/(?<word>\p{L}+)|(?<number>\d+)/u, text, capture: :all_names)
  def source, do: Regex.source(@heading)
end
"###;

const PROBE: &str = r###"
IO.inspect(ReLiteral.branch_reset("b"))
IO.inspect(ReLiteral.branch_reset("c"))
IO.inspect(ReLiteral.heading("## Title ##"))
IO.inspect(ReLiteral.heading("plain"))
IO.inspect(ReLiteral.scan("né 42"))
IO.inspect(ReLiteral.source())
"###;

const EXPECTED: &str = r###"["b", "b"]
nil
["## Title ##", "##", "Title"]
nil
[["", "né"], ["42", ""]]
"\\A(\\\#{1,6})\\s+(?|(.*?)\\s*#*\\s*\\z|(.*))"
"###;

/// `dreamvm <tool>` on the embedded runtime: no host OTP or Elixir roots.
fn embedded(tool: &str) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg(tool)
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .env("DREAMVM_LOG", "warn");
    command
}

fn run(mut command: Command, dir: &Path, what: &str) -> String {
    command.current_dir(dir);
    let output = support::run_bounded(command, support::scaled(Duration::from_secs(3)));
    assert!(
        !output.timed_out,
        "{what} timed out; stderr:\n{}",
        output.stderr
    );
    assert_eq!(
        output.code(),
        0,
        "{what} failed\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    output.stdout
}

#[test]
fn regex_literals_work_compiled_by_dream_and_by_host_elixir() {
    let Some(elixir_root) = support::elixir_root() else {
        return;
    };
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let dir = support::tempdir("elixir-regex-literal");
    std::fs::write(dir.join("re_literal.ex"), MODULE).expect("write the module");
    for out in ["by_dream", "by_host"] {
        std::fs::create_dir(dir.join(out)).expect("create an output directory");
    }

    // Compiled and run by the embedded Elixir.
    let mut compile = embedded("elixirc");
    compile.args(["-o", "by_dream", "re_literal.ex"]);
    run(compile, &dir, "dreamvm elixirc");
    let mut probe = embedded("elixir");
    probe.args(["-pa", "by_dream", "-e", PROBE]);
    assert_eq!(run(probe, &dir, "the module DREAM compiled"), EXPECTED);

    // Compiled by the host Elixir on the host OTP, whose exported patterns
    // carry serialized programs; the host's own answers are the reference.
    let host_path = support::toolchains_path(&[&elixir_root, &otp_root]);
    let mut compile = Command::new(support::tool_bin(&elixir_root, "elixirc"));
    compile
        .args(["-o", "by_host", "re_literal.ex"])
        .env("PATH", &host_path);
    run(compile, &dir, "host elixirc");
    let mut reference = Command::new(support::tool_bin(&elixir_root, "elixir"));
    reference
        .args(["-pa", "by_host", "-e", PROBE])
        .env("PATH", &host_path);
    assert_eq!(run(reference, &dir, "host elixir"), EXPECTED);
    let mut probe = embedded("elixir");
    probe.args(["-pa", "by_host", "-e", PROBE]);
    assert_eq!(
        run(probe, &dir, "the module host Elixir compiled"),
        EXPECTED
    );
}
