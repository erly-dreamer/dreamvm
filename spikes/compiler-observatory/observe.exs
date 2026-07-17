# THROWAWAY SPIKE CODE — see spikes/compiler-observatory/README.md.
#
# The observatory driver. Run under the DREAM-hosted Elixir:
#
#   $DREAM_CLI_BIN elixir observe.exs
#
# (and under the host `mise exec -- elixir observe.exs` as the oracle).
#
# It compiles sample/counter_live.ex with a compilation tracer installed
# and phoenix_live_view (acceptance-app pin) on the code path, then
# harvests four sources:
#   1. tracer events (macro expansion sites, struct expansions, on_module)
#   2. the Phoenix.LiveView behaviour: callbacks + @callback typespecs
#   3. the HEEx template's per-dynamic assigns sets, recovered from the
#      compiled module's elixir_v1 debug_info (the Engine embeds them as
#      Phoenix.LiveView.Engine.changed_assign?(changed, :key) checks)
#   4. inferred set-theoretic signatures from the ExCk chunk, rendered
#      through Module.Types.Descr
# and writes out/harvest.json.

build_lib = Path.expand("../../acceptance/phoenix_app/_build/prod/lib", __DIR__)

unless File.dir?(build_lib) do
  IO.puts(:stderr, "missing #{build_lib}; run mix deps.get + MIX_ENV=prod mix deps.compile first")
  System.halt(1)
end

for ebin <- Path.wildcard(Path.join(build_lib, "*/ebin")), do: Code.prepend_path(ebin)

# Let cross-module inference consult the dependency apps' ExCk signatures.
for app <- [:phoenix_live_view, :phoenix, :phoenix_html, :phoenix_template] do
  _ = Application.load(app)
end

Code.put_compiler_option(:infer_signatures, [:elixir, :phoenix_live_view, :phoenix])

:ets.new(:spike_events, [:named_table, :public, :duplicate_bag])

defmodule Spike.Tracer do
  # Tracers run inside compiler processes; the ETS table is the shared sink.
  def trace(event, env) do
    case event do
      {:remote_macro, meta, module, name, arity} ->
        :ets.insert(:spike_events, {:macro_event, "remote_macro", meta[:line], inspect(module), name, arity})

      {:imported_macro, meta, module, name, arity} ->
        :ets.insert(:spike_events, {:macro_event, "imported_macro", meta[:line], inspect(module), name, arity})

      {:local_macro, meta, name, arity} ->
        :ets.insert(:spike_events, {:macro_event, "local_macro", meta[:line], "(local)", name, arity})

      {:struct_expansion, meta, module, keys} ->
        :ets.insert(:spike_events, {:struct_event, meta[:line], inspect(module), inspect(keys)})

      {:on_module, bytecode, _} ->
        :ets.insert(:spike_events, {:on_module, env.module, bytecode})

      _ ->
        :ok
    end

    :ok
  end
end

Code.put_compiler_option(:tracers, [Spike.Tracer])

[{mod, bin} | _] =
  __DIR__ |> Path.join("sample/counter_live.ex") |> Code.compile_file() |> Enum.reverse()

IO.puts("compiled #{inspect(mod)} (#{byte_size(bin)} bytes)")

# --- 1. tracer events ---------------------------------------------------

macro_events =
  for {:macro_event, kind, line, module, name, arity} <- :ets.tab2list(:spike_events) do
    %{kind: kind, line: line, module: module, name: name, arity: arity}
  end
  |> Enum.sort_by(&{&1.line || 0, &1.kind, &1.name})

on_module_mods =
  for {:on_module, m, _} <- :ets.tab2list(:spike_events), do: inspect(m)

# --- 2. the behaviour ---------------------------------------------------

plv_beam = File.read!(Path.join(build_lib, "phoenix_live_view/ebin/Elixir.Phoenix.LiveView.beam"))

callbacks = Phoenix.LiveView.behaviour_info(:callbacks)
optional = Phoenix.LiveView.behaviour_info(:optional_callbacks)

{:ok, cb_specs} = Code.Typespec.fetch_callbacks(plv_beam)

callback_specs =
  for {{name, arity}, specs} <- Enum.sort(cb_specs), into: %{} do
    rendered =
      Enum.map(specs, fn spec ->
        name |> Code.Typespec.spec_to_quoted(spec) |> Macro.to_string()
      end)

    {"#{name}/#{arity}", rendered}
  end

# --- 3. HEEx per-dynamic assigns sets ----------------------------------

{:ok, {^mod, [{:debug_info, {:debug_info_v1, :elixir_erl, {:elixir_v1, dbgi_map, _}}}]}} =
  :beam_lib.chunks(bin, [:debug_info])

{_fa, _kind, _meta, render_clauses} =
  Enum.find(dbgi_map.definitions, fn {{name, arity}, _, _, _} -> name == :render and arity == 1 end)

collect_changed_keys = fn ast ->
  {_, keys} =
    Macro.prewalk(ast, [], fn
      {{:., _, [Phoenix.LiveView.Engine, :changed_assign?]}, _, [_changed, key]} = node, acc ->
        {node, [key | acc]}

      {{:., _, [Phoenix.LiveView.Engine, :nested_changed_assign?]}, _, [path | _]} = node, acc
      when is_list(path) ->
        {node, [path | acc]}

      node, acc ->
        {node, acc}
    end)

  Enum.reverse(keys)
end

# Each dynamic slot is an assignment `vN = case <changed checks> do ...`;
# the case *subject* carries the slot's dependency set. The clause records
# are 4-tuples (leaves to Macro.prewalk), so walk the bodies explicitly.
render_bodies = Enum.map(render_clauses, fn {_meta, _args, _guards, body} -> body end)

{_, slot_deps} =
  Macro.prewalk(render_bodies, [], fn
    {:=, _, [{var_name, _, _}, {:case, _, [subject | _]}]} = node, acc when is_atom(var_name) ->
      case collect_changed_keys.(subject) do
        [] -> {node, acc}
        keys -> {node, [%{slot: Atom.to_string(var_name), deps: Enum.map(keys, &inspect/1)} | acc]}
      end

    node, acc ->
      {node, acc}
  end)

slot_deps = Enum.reverse(slot_deps)

all_assigns =
  slot_deps |> Enum.flat_map(& &1.deps) |> Enum.uniq()

# Keep the expanded render body around for inspection.
File.mkdir_p!(Path.join(__DIR__, "out"))

File.write!(
  Path.join(__DIR__, "out/render_expanded.txt"),
  Macro.to_string({:__block__, [], Enum.map(render_clauses, fn {_m, _a, _g, body} -> body end)})
)

# --- 3b. event clause patterns + mount assign literals ------------------
# The event vocabulary ("inc"/"set" + payload keys) and the initial-assign
# literals are not representable in the set-theoretic signatures (no string
# singletons; assign/2 washes to dynamic()), but both sit in the expanded
# definitions, so harvest them from the same debug_info.

find_def = fn name, arity ->
  Enum.find(dbgi_map.definitions, fn {{n, a}, _, _, _} -> n == name and a == arity end)
end

literal_type = fn
  v when is_integer(v) -> "integer"
  v when is_float(v) -> "float"
  v when is_binary(v) -> "binary"
  v when is_boolean(v) -> "boolean"
  v when is_atom(v) -> "atom"
  _ -> "term"
end

event_clauses =
  case find_def.(:handle_event, 3) do
    {_, _, _, clauses} ->
      for {_meta, [event_pat, params_pat, _socket], _guards, _body} <- clauses do
        payload_keys =
          case params_pat do
            {:%{}, _, pairs} -> for {k, _v} <- pairs, is_binary(k), do: k
            _ -> []
          end

        %{event: inspect(event_pat), payload_keys: payload_keys}
      end

    nil ->
      []
  end

mount_assign_literals =
  case find_def.(:mount, 3) do
    {_, _, _, clauses} ->
      bodies = Enum.map(clauses, fn {_m, _a, _g, body} -> body end)

      {_, found} =
        Macro.prewalk(bodies, [], fn
          {{:., _, [Phoenix.Component, :assign]}, _, [_socket, kw]} = node, acc when is_list(kw) ->
            fields =
              for {k, v} <- kw, is_atom(k), do: %{field: Atom.to_string(k), literal_type: literal_type.(v)}

            {node, acc ++ fields}

          node, acc ->
            {node, acc}
        end)

      found

    nil ->
      []
  end

# --- 4. inferred signatures (ExCk) --------------------------------------

render_sig = fn beam_bin ->
  case :beam_lib.chunks(beam_bin, [~c"ExCk"]) do
    {:ok, {_, [{~c"ExCk", chunk}]}} ->
      {version, contents} = :erlang.binary_to_term(chunk)

      sigs =
        for {{name, arity}, %{sig: {tag, _domain, clauses}}} <- Enum.sort(contents.exports),
            tag in [:infer, :strong],
            into: %{} do
          rendered =
            Enum.map(clauses, fn {args, ret} ->
              args_s = Enum.map_join(args, ", ", &Module.Types.Descr.to_quoted_string/1)
              "(#{args_s}) -> #{Module.Types.Descr.to_quoted_string(ret)}"
            end)

          {"#{name}/#{arity}", %{tag: tag, clauses: rendered}}
        end

      %{version: inspect(version), sigs: sigs}

    _ ->
      %{version: nil, sigs: %{}}
  end
end

sample_exck = render_sig.(bin)

# Fusion probe: what do callers see of Phoenix.Component.assign/2?
component_beam =
  File.read!(Path.join(build_lib, "phoenix_live_view/ebin/Elixir.Phoenix.Component.beam"))

component_exck = render_sig.(component_beam)

assign_sigs =
  component_exck.sigs
  |> Enum.filter(fn {k, _} -> String.starts_with?(k, "assign/") or String.starts_with?(k, "update/") end)
  |> Map.new()

# --- write the harvest ---------------------------------------------------

harvest = %{
  host: %{
    runtime: :erlang.system_info(:machine) |> List.to_string(),
    elixir: System.version(),
    otp: :erlang.system_info(:otp_release) |> List.to_string()
  },
  macro_events: macro_events,
  on_module: on_module_mods,
  behaviour: %{
    callbacks: Enum.map(Enum.sort(callbacks), fn {n, a} -> "#{n}/#{a}" end),
    optional_callbacks: Enum.map(Enum.sort(optional), fn {n, a} -> "#{n}/#{a}" end),
    callback_specs: callback_specs
  },
  template: %{
    slot_deps: slot_deps,
    all_assigns: all_assigns
  },
  events: event_clauses,
  mount_assigns: mount_assign_literals,
  inferred: %{
    sample_module: sample_exck,
    phoenix_component_assign: assign_sigs
  }
}

File.write!(Path.join(__DIR__, "out/harvest.json"), JSON.encode!(harvest))
IO.puts("harvest written: out/harvest.json")
IO.puts("template assigns: #{inspect(all_assigns)}")
IO.puts("slots: #{inspect(slot_deps)}")
