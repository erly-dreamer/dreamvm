//! Child language tools launched by BEAM code return to the generated binary.

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use support::{dream_bin, tempdir};

fn build_elixir_application() -> (PathBuf, PathBuf) {
    let workspace = tempdir("child-tools-build");
    let manifest = workspace.join("dream.build.toml");
    let output = workspace.join("dist/dreamvm");
    std::fs::write(&manifest, "[runtime]\nprofile = \"elixir\"\n").expect("write build manifest");

    let mut build = assert_cmd::Command::new(dream_bin());
    let built = build
        .args(["build", "--manifest"])
        .arg(&manifest)
        .args(["--output"])
        .arg(&output)
        .timeout(Duration::from_secs(1800))
        .output()
        .expect("build generated application");
    assert!(
        built.status.success(),
        "generated application build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    (workspace, output)
}

fn write_alias_project(project: &Path) -> PathBuf {
    std::fs::create_dir_all(project.join("lib")).expect("create alias project");
    let marker = project.join("child-result.txt");
    std::fs::write(
        project.join("mix.exs"),
        r#"defmodule ChildAliasProbe.MixProject do
  use Mix.Project

  def project do
    [
      app: :child_alias_probe,
      version: "0.1.0",
      elixir: ">= 1.20.0-rc.0",
      aliases: [child_roundtrip: &child_roundtrip/1]
    ]
  end

  defp child_roundtrip(_args) do
    expression = ~S"""
    parent = System.fetch_env!("DREAM_ALIAS_PARENT_PID")
    child = System.pid()
    if parent == child, do: raise("mix alias did not start a child VM")

    path = System.find_executable("mix") || raise("child cannot find mix")
    target =
      case File.read_link(path) do
        {:ok, link} -> Path.expand(link, Path.dirname(path))
        {:error, :einval} -> path
      end

    File.write!(
      System.fetch_env!("DREAM_CHILD_MARKER"),
      Enum.join([
        "result=" <> ChildAliasProbe.result(),
        "parent=" <> parent,
        "child=" <> child,
        "tool=" <> target
      ], "\n")
    )
    """

    {output, status} =
      System.cmd("mix", ["run", "--no-start", "-e", expression],
        env: [{"DREAM_ALIAS_PARENT_PID", System.pid()}],
        stderr_to_stdout: true
      )

    IO.write(output)
    if status != 0, do: Mix.raise("child mix failed with status #{status}")
  end
end
"#,
    )
    .expect("write alias mix project");
    std::fs::write(
        project.join("lib/child_alias_probe.ex"),
        r#"defmodule ChildAliasProbe do
  def result, do: "compiled-and-ran-project-code"
end
"#,
    )
    .expect("write alias project module");
    marker
}

fn generated_mix(binary: &Path, project: &Path, empty_path: &Path) -> assert_cmd::Command {
    let mut command = assert_cmd::Command::new(binary);
    command
        .arg("mix")
        .current_dir(project)
        .env_clear()
        .env("HOME", project.join(".home"))
        .env("MIX_HOME", project.join(".mix"))
        .env("HEX_HOME", project.join(".hex"))
        .env("PATH", empty_path)
        .env("DREAM_LOG", "warn")
        .timeout(Duration::from_secs(240));
    command
}

#[cfg(unix)]
#[test]
#[ignore = "assembles an Elixir application and boots nested Mix runtimes"]
fn generated_application_routes_a_mix_alias_child_to_itself() {
    let (_build_workspace, built) = build_elixir_application();
    let runtime = tempdir("child-tools-runtime");
    let binary = runtime.join("dreamvm");
    let empty_path = runtime.join("empty-path");
    std::fs::copy(&built, &binary).expect("copy generated application");
    std::fs::create_dir(&empty_path).expect("create empty host PATH");

    let alias_project = runtime.join("alias-project");
    let marker = write_alias_project(&alias_project);
    let alias = generated_mix(&binary, &alias_project, &empty_path)
        .arg("child_roundtrip")
        .env("DREAM_CHILD_MARKER", &marker)
        .output()
        .expect("run Mix child alias");
    assert!(
        alias.status.success(),
        "Mix child alias failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&alias.stdout),
        String::from_utf8_lossy(&alias.stderr)
    );

    let marker = std::fs::read_to_string(&marker).expect("child Mix must write its result");
    assert!(
        marker
            .lines()
            .any(|line| line == "result=compiled-and-ran-project-code"),
        "child Mix did not compile and run project code: {marker}"
    );
    let parent = marker
        .lines()
        .find_map(|line| line.strip_prefix("parent="))
        .expect("alias parent pid");
    let child = marker
        .lines()
        .find_map(|line| line.strip_prefix("child="))
        .expect("alias child pid");
    assert_ne!(parent, child, "alias work did not run in a child VM");
    let child_tool = marker
        .lines()
        .find_map(|line| line.strip_prefix("tool="))
        .expect("child mix target");
    assert_eq!(
        std::fs::canonicalize(child_tool).expect("resolve child mix target"),
        std::fs::canonicalize(&binary).expect("resolve generated application"),
        "child Mix escaped to another executable"
    );
}
