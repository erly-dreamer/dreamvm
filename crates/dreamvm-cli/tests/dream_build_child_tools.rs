//! A generated Elixir runtime serves its bundled language tools itself.
//!
//! Direct launches: the binary answers Mix help as `<binary> mix --help`,
//! `<binary> mix -h` and through a `mix` basename link, and runs `elixir -S
//! mix`, `iex -S mix` and `erl` with an empty host PATH.
//!
//! Nested launches: child tools that BEAM code starts (`mix cmd`, a Mix alias
//! running a nested `mix run`, ports) resolve back to the generated binary
//! rather than to a host installation.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use support::{TempDir, dream_bin, elixir_root, tempdir, tool_bin};

fn build_elixir_runtime() -> (TempDir, PathBuf) {
    let workspace = tempdir("child-tools-build");
    let manifest = workspace.join("dreamvm.toml");
    let output = workspace.join("dist/guide");
    std::fs::write(
        &manifest,
        "[project]\nruntime = \"elixir\"\n\n[build]\nsnapshot = false\n",
    )
    .expect("write build manifest");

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
    parent = System.fetch_env!("DREAMVM_ALIAS_PARENT_PID")
    child = System.pid()
    if parent == child, do: raise("mix alias did not start a child VM")

    path = System.find_executable("mix") || raise("child cannot find mix")
    target =
      case File.read_link(path) do
        {:ok, link} -> Path.expand(link, Path.dirname(path))
        {:error, :einval} -> path
        {:error, reason} -> raise("cannot inspect #{path}: #{inspect(reason)}")
      end

    File.write!(
      System.fetch_env!("DREAMVM_CHILD_MARKER"),
      Enum.join([
        "result=" <> ChildAliasProbe.result(),
        "parent=" <> parent,
        "child=" <> child,
        "tool=" <> target
      ], "\n")
    )
    """

    status =
      Mix.shell().cmd({"mix", ["run", "--no-start", "-e", expression]},
        env: [{"DREAMVM_ALIAS_PARENT_PID", System.pid()}],
        stderr_to_stdout: true
      )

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

fn write_partition_project(project: &Path) {
    std::fs::create_dir_all(project).expect("create partition project");
    std::fs::write(
        project.join("mix.exs"),
        r#"defmodule PartitionProbe.MixProject do
  use Mix.Project

  def project do
    [
      app: :partition_probe,
      version: "0.1.0",
      elixir: ">= 1.20.0-rc.0",
      deps: [
        {:dep_one, path: "deps/dep_one"},
        {:dep_two, path: "deps/dep_two"}
      ]
    ]
  end
end
"#,
    )
    .expect("write partition root project");

    for (app, module) in [("dep_one", "DepOne"), ("dep_two", "DepTwo")] {
        let root = project.join("deps").join(app);
        std::fs::create_dir_all(root.join("lib")).expect("create partition dependency");
        std::fs::write(
            root.join("mix.exs"),
            format!(
                r#"defmodule {module}.MixProject do
  use Mix.Project

  def project do
    [app: :{app}, version: "0.1.0", elixir: ">= 1.20.0-rc.0"]
  end
end
"#
            ),
        )
        .expect("write partition dependency project");
        std::fs::write(
            root.join("lib").join(format!("{app}.ex")),
            format!("defmodule {module} do\n  def ready?, do: true\nend\n"),
        )
        .expect("write partition dependency module");
    }
}

fn generated_mix(binary: &Path, project: &Path, empty_path: &Path) -> assert_cmd::Command {
    generated_tool(binary, project, empty_path, "mix")
}

fn generated_tool(
    binary: &Path,
    working_dir: &Path,
    empty_path: &Path,
    tool: &str,
) -> assert_cmd::Command {
    let mut command = assert_cmd::Command::new(binary);
    command
        .arg(tool)
        .current_dir(working_dir)
        .env_clear()
        .env("HOME", working_dir.join(".home"))
        .env("MIX_HOME", working_dir.join(".mix"))
        .env("HEX_HOME", working_dir.join(".hex"))
        .env("PATH", empty_path)
        .env("DREAMVM_LOG", "warn")
        .timeout(Duration::from_secs(240));
    command
}

#[cfg(unix)]
#[test]
#[ignore = "assembles an Elixir application and boots nested Mix runtimes"]
fn generated_application_keeps_mix_help_and_child_tools_self_contained() {
    let (_build_workspace, built) = build_elixir_runtime();
    let runtime = tempdir("child-tools-runtime");
    let binary = runtime.join("guide");
    let empty_path = runtime.join("empty-path");
    std::fs::copy(&built, &binary).expect("copy generated application");
    std::fs::create_dir(&empty_path).expect("create empty host PATH");

    let namespaced_help = Command::new(&binary)
        .args(["mix", "--help"])
        .current_dir(&runtime)
        .env_clear()
        .env("HOME", runtime.join(".home"))
        .env("PATH", &empty_path)
        .output()
        .expect("run generated application's Mix help");
    assert!(
        namespaced_help.status.success() && namespaced_help.stderr.is_empty(),
        "generated Mix help failed with {}:\nstdout:\n{}\nstderr:\n{}",
        namespaced_help.status,
        String::from_utf8_lossy(&namespaced_help.stdout),
        String::from_utf8_lossy(&namespaced_help.stderr)
    );
    let namespaced_help_bytes = namespaced_help.stdout;
    let namespaced_help = String::from_utf8_lossy(&namespaced_help_bytes);
    for expected in [
        "Usage: guide mix [TASK]",
        "-h, --help",
        "-v, --version",
        "guide mix help --search PATTERN",
        "guide mix help --names",
        "guide mix help --aliases",
        "guide mix help app:APP",
    ] {
        assert!(
            namespaced_help.contains(expected),
            "generated Mix help omitted {expected:?}:\n{namespaced_help}"
        );
    }
    assert!(!namespaced_help.contains("dreamvm mix"));
    let short_help = Command::new(&binary)
        .args(["mix", "-h"])
        .current_dir(&runtime)
        .env_clear()
        .env("HOME", runtime.join(".home"))
        .env("PATH", &empty_path)
        .output()
        .expect("run generated application's short Mix help");
    assert_eq!(short_help.status.code(), Some(0));
    assert_eq!(short_help.stdout, namespaced_help_bytes);
    assert!(short_help.stderr.is_empty());

    let mix_link = runtime.join("mix");
    std::os::unix::fs::symlink(&binary, &mix_link).expect("create generated Mix basename");
    let actual_help = Command::new(&mix_link)
        .arg("--help")
        .current_dir(&runtime)
        .env_clear()
        .env("HOME", runtime.join(".home"))
        .env("PATH", &empty_path)
        .output()
        .expect("run generated Mix basename help");
    let Some(elixir_root) = elixir_root() else {
        return;
    };
    let upstream_mix = tool_bin(&elixir_root, "mix");
    // The generated tool ran with an empty environment, so in the C locale, where
    // OTP resolves the native name encoding to latin1 and Elixir warns about it.
    // Pinned Mix keeps the host PATH it needs but runs in the same locale.
    let expected_help = Command::new(&upstream_mix)
        .arg("--help")
        .current_dir(&runtime)
        .env("HOME", runtime.join(".home"))
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .env_remove("LANG")
        .output()
        .expect("run pinned Mix help");
    assert_eq!(actual_help.status.code(), expected_help.status.code());
    assert_eq!(actual_help.stdout, expected_help.stdout);
    assert_eq!(actual_help.stderr, expected_help.stderr);

    // `-S mix` normally asks Elixir to require the installed `bin/mix` script.
    // A generated application has only this executable, so the launcher must
    // call the equivalent embedded Mix entry point instead of finding a
    // `mix -> guide` link and parsing the ELF as Elixir source.
    let elixir_mix = generated_tool(&binary, &runtime, &empty_path, "elixir")
        .args(["-S", "mix", "--version"])
        .output()
        .expect("run generated elixir -S mix");
    assert!(
        elixir_mix.status.success(),
        "generated elixir -S mix failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&elixir_mix.stdout),
        String::from_utf8_lossy(&elixir_mix.stderr)
    );
    assert!(
        String::from_utf8_lossy(&elixir_mix.stdout)
            .lines()
            .any(|line| line.starts_with("Mix ")),
        "generated elixir -S mix did not reach bundled Mix:\n{}",
        String::from_utf8_lossy(&elixir_mix.stdout)
    );

    // Hermetic mode keeps the generated application's own language tools but
    // does not inherit host variables. Launch Mix directly through a port so
    // the probe needs no shell or other host executable.
    let hermetic_mix = generated_tool(&binary, &runtime, &empty_path, "erl")
        .args([
            "--beam-env",
            "empty",
            "--",
            "-noshell",
            "-eval",
            r#"
Mix = os:find_executable("mix"),
Home = os:getenv("HOME"),
true = filename:dirname(filename:dirname(Mix)) =:= filename:dirname(Home),
Port = open_port({spawn_executable, Mix},
                 [{args, ["--version"]}, binary, exit_status,
                  use_stdio, stderr_to_stdout]),
Collect = fun Self(Chunks) ->
    receive
        {Port, {data, Data}} -> Self([Data | Chunks]);
        {Port, {exit_status, Status}} ->
            {Status, iolist_to_binary(lists:reverse(Chunks))}
    after 30000 ->
        erlang:error(child_mix_timeout)
    end
end,
case Collect([]) of
    {0, Output} ->
        case binary:match(Output, <<"Mix ">>) of
            nomatch -> io:format("unexpected Mix output: ~ts~n", [Output]), halt(18);
            _ -> io:format("HERMETIC_CHILD_MIX_OK~n"), halt(0)
        end;
    {Status, Output} ->
        io:format("child Mix failed (~p): ~ts~n", [Status, Output]),
        halt(17)
end
"#,
        ])
        .output()
        .expect("run generated hermetic Mix child");
    assert!(
        hermetic_mix.status.success(),
        "generated hermetic Mix child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&hermetic_mix.stdout),
        String::from_utf8_lossy(&hermetic_mix.stderr)
    );
    assert!(
        String::from_utf8_lossy(&hermetic_mix.stdout)
            .lines()
            .any(|line| line == "HERMETIC_CHILD_MIX_OK"),
        "generated hermetic Mix child did not report success:\n{}",
        String::from_utf8_lossy(&hermetic_mix.stdout)
    );

    // IEx stays interactive after Mix returns, so make the Mix task halt after
    // writing an observable result. Reaching that expression proves `iex -S
    // mix` loaded Mix from the single executable with the host PATH empty.
    let iex_mix = generated_tool(&binary, &runtime, &empty_path, "iex")
        .args([
            "-S",
            "mix",
            "run",
            "--no-mix-exs",
            "-e",
            r#"IO.puts("IEX_MIX_OK"); System.halt(0)"#,
        ])
        .output()
        .expect("run generated iex -S mix");
    assert!(
        iex_mix.status.success(),
        "generated iex -S mix failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&iex_mix.stdout),
        String::from_utf8_lossy(&iex_mix.stderr)
    );
    assert!(
        String::from_utf8_lossy(&iex_mix.stdout)
            .lines()
            .any(|line| line == "IEX_MIX_OK"),
        "generated iex -S mix did not run its Mix task:\n{}",
        String::from_utf8_lossy(&iex_mix.stdout)
    );

    // `mix cmd` uses Mix.shell().cmd with the executable-and-arguments form.
    // The nested bare `mix` must resolve through the VM's private PATH even
    // when the host PATH has no tools at all.
    let direct_mix_cmd = generated_mix(&binary, &runtime, &empty_path)
        .args(["cmd", "mix", "--version"])
        .output()
        .expect("run direct mix cmd child");
    assert!(
        direct_mix_cmd.status.success(),
        "direct mix cmd child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&direct_mix_cmd.stdout),
        String::from_utf8_lossy(&direct_mix_cmd.stderr)
    );
    assert!(
        String::from_utf8_lossy(&direct_mix_cmd.stdout)
            .lines()
            .any(|line| line.starts_with("Mix ")),
        "direct mix cmd did not reach bundled Mix:\n{}",
        String::from_utf8_lossy(&direct_mix_cmd.stdout)
    );

    // `mix cmd --shell` is a different upstream path: System.shell first needs
    // an OS shell, then that shell resolves `mix` through PATH. Supply only the
    // platform shell outside DREAM's private tool directory. This keeps the
    // runtime dependency explicit while proving the child Mix still comes
    // from the generated application rather than a host Elixir installation.
    let shell_path = runtime.join("shell-path");
    std::fs::create_dir(&shell_path).expect("create shell-only host PATH");
    std::os::unix::fs::symlink("/bin/sh", shell_path.join("sh"))
        .expect("expose the platform shell");
    let shell_mix_cmd = generated_mix(&binary, &runtime, &shell_path)
        .args(["cmd", "--shell", "mix", "--version"])
        .output()
        .expect("run shell-mediated mix cmd child");
    assert!(
        shell_mix_cmd.status.success(),
        "shell-mediated mix cmd child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&shell_mix_cmd.stdout),
        String::from_utf8_lossy(&shell_mix_cmd.stderr)
    );
    assert!(
        String::from_utf8_lossy(&shell_mix_cmd.stdout)
            .lines()
            .any(|line| line.starts_with("Mix ")),
        "shell-mediated mix cmd did not reach bundled Mix:\n{}",
        String::from_utf8_lossy(&shell_mix_cmd.stdout)
    );

    let alias_project = runtime.join("alias-project");
    let marker = write_alias_project(&alias_project);
    let alias = generated_mix(&binary, &alias_project, &empty_path)
        .arg("child_roundtrip")
        .env("DREAMVM_CHILD_MARKER", &marker)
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

    let partition_project = runtime.join("partition-project");
    write_partition_project(&partition_project);
    let partition = generated_mix(&binary, &partition_project, &empty_path)
        .args(["deps.compile", "--force"])
        .env("MIX_OS_DEPS_COMPILE_PARTITION_COUNT", "2")
        .output()
        .expect("run partitioned dependency compilation");
    assert!(
        partition.status.success(),
        "partitioned dependency compilation failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&partition.stdout),
        String::from_utf8_lossy(&partition.stderr)
    );
    let partition_output = format!(
        "{}{}",
        String::from_utf8_lossy(&partition.stdout),
        String::from_utf8_lossy(&partition.stderr)
    );
    assert!(
        partition_output.contains("running across 2 OS processes"),
        "Mix did not use its OS-partition compiler:\n{partition_output}"
    );
    for (app, module) in [
        ("dep_one", "Elixir.DepOne.beam"),
        ("dep_two", "Elixir.DepTwo.beam"),
    ] {
        let beam = partition_project
            .join("_build/dev/lib")
            .join(app)
            .join("ebin")
            .join(module);
        assert!(
            beam.is_file(),
            "partitioned Mix did not compile {app}: {}",
            beam.display()
        );
    }
}
