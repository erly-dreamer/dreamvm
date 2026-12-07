# Reports the active Mix project's environment, packages, and source paths.
#
# `dreamvm` runs this before it builds a project's Rust crates. It loads
# `mix.exs` the way `Mix.CLI` does, so `MIX_ENV`, `MIX_TARGET`, `def cli`
# preferences, and `System.argv()` select the same dependencies the real task
# will see. It runs no task, fetches nothing, and writes only the report file.
report = System.fetch_env!("DREAMVM_PROBE_REPORT")
System.delete_env("DREAMVM_PROBE_REPORT")
args = System.argv()
mix_exs = System.get_env("MIX_EXS") || "mix.exs"

Mix.start()
Mix.shell(Mix.Shell.Quiet)

config = Path.join(Mix.Utils.mix_config(), "config.exs")
if File.regular?(config), do: Mix.Tasks.Loadconfig.load_compile(config)

Mix.ProjectStack.post_config(state_loader: {:cli, List.first(args)})
Code.put_compiler_option(:no_warn_undefined, :all)
Code.compile_file(mix_exs)

# `nil` when `mix.exs` defines no project, which Mix accepts.
project = Mix.Project.get()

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

  if project && (env || target) do
    %{name: name, file: file} = Mix.Project.pop()
    Mix.Project.push(name, file)
  end
end

# Without Hex, Mix finds no SCM for a Hex dependency and cannot load the
# project, so nothing it compiles can use one yet. `mix local.hex` must still
# run. Any other error is the project's.
deps =
  try do
    if project, do: Mix.Dep.cached(), else: []
  rescue
    error in Mix.Error ->
      needs_hex = String.starts_with?(error.message, "Could not find an SCM for dependency ")
      if needs_hex and not Code.ensure_loaded?(Hex), do: [], else: reraise(error, __STACKTRACE__)
  end

# A dependency that is not fetched yet has no directory.
deps = Enum.filter(deps, &File.dir?(&1.opts[:dest]))
{fetched, own} = Enum.split_with(deps, & &1.scm.fetchable?())
paths = fn deps -> deps |> Enum.map(&Path.expand(&1.opts[:dest])) |> Enum.sort() end

# The directories the current project compiles. An umbrella compiles none.
sources = fn ->
  config = Mix.Project.config()
  expand = fn paths -> Enum.map(paths || [], &Path.expand/1) end

  if Mix.Project.umbrella?(config),
    do: {[], []},
    else: {expand.(config[:elixirc_paths]), expand.(config[:erlc_paths])}
end

dep_sources =
  Enum.map(deps, fn dep ->
    if Mix.Dep.mix?(dep) and File.regular?(Path.join(dep.opts[:dest], "mix.exs")),
      do: Mix.Dep.in_dependency(dep, fn _ -> sources.() end),
      else: {[], [Path.expand("src", dep.opts[:dest])]}
  end)

{elixir, erlang} = Enum.unzip([sources.() | dep_sources])
apps = Map.values((project && Mix.Project.apps_paths()) || %{})

graph = %{
  project: File.cwd!(),
  mix_env: Atom.to_string(Mix.env()),
  mix_target: Atom.to_string(Mix.target()),
  build_path: Mix.Project.build_path(),
  deps_path: Mix.Project.deps_path(),
  lockfile: Path.expand(Mix.Project.config()[:lockfile]),
  own_packages: Enum.uniq([File.cwd!() | Enum.map(apps, &Path.expand/1)] ++ paths.(own)),
  fetched_packages: paths.(fetched),
  elixir_sources: elixir |> Enum.concat() |> Enum.uniq() |> Enum.sort(),
  erlang_sources: erlang |> Enum.concat() |> Enum.uniq() |> Enum.sort()
}

File.write!(report, JSON.encode!(graph))
