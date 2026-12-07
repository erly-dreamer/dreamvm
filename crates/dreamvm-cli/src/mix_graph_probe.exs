# Reports the active Mix project's environment and package directories.
#
# `dreamvm` runs this before it builds a project's Rust crates. It loads
# `mix.exs` the way `Mix.CLI` does, so `MIX_ENV`, `MIX_TARGET`, and `def cli`
# preferences select the same dependencies the real task will see. It runs no
# task, fetches nothing, and writes only the report file.
[report | args] = System.argv()
mix_exs = System.get_env("MIX_EXS") || "mix.exs"

Mix.start()
Mix.shell(Mix.Shell.Quiet)

config = Path.join(Mix.Utils.mix_config(), "config.exs")
if File.regular?(config), do: Mix.Tasks.Loadconfig.load_compile(config)

Mix.ProjectStack.post_config(state_loader: {:cli, List.first(args)})
Code.put_compiler_option(:no_warn_undefined, :all)
Code.compile_file(mix_exs)

project = Mix.Project.get!()

# Projects without `def cli` may still use the older `:preferred_cli_env`.
unless function_exported?(project, :cli, 0) do
  config = Mix.Project.config()
  task = String.to_atom(List.first(args) || config[:default_task] || "run")

  env =
    if System.get_env("MIX_ENV") == nil,
      do: config[:preferred_cli_env][task] || Mix.CLI.preferred_cli_env(task)

  target = if System.get_env("MIX_TARGET") == nil, do: config[:preferred_cli_target][task]
  if env, do: Mix.env(env)
  if target, do: Mix.target(target)

  if env || target do
    %{name: name, file: file} = Mix.Project.pop()
    Mix.Project.push(name, file)
  end
end

deps_path = Mix.Project.deps_path()

# A package under the dependency directory was fetched; every other one is the
# user's own source: the project, its umbrella applications, and `path:` deps.
{fetched, own} =
  Mix.Project.deps_paths()
  |> Map.values()
  |> Enum.map(&Path.expand/1)
  |> Enum.filter(&File.dir?/1)
  |> Enum.split_with(&String.starts_with?(&1, deps_path <> "/"))

apps = Map.values(Mix.Project.apps_paths() || %{})

graph = %{
  mix_env: Atom.to_string(Mix.env()),
  mix_target: Atom.to_string(Mix.target()),
  build_path: Mix.Project.build_path(),
  own_packages: Enum.uniq([File.cwd!() | Enum.map(apps, &Path.expand/1)] ++ Enum.sort(own)),
  fetched_packages: Enum.sort(fetched)
}

File.write!(report, JSON.encode!(graph))
