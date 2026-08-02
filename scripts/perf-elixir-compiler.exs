count =
  case System.argv() do
    [value] ->
      case Integer.parse(value) do
        {count, ""} when count >= 0 -> count
        _ -> raise "EXPRESSION_COUNT must be a non-negative integer, got: #{inspect(value)}"
      end

    _ ->
      raise "usage: perf-elixir-compiler.exs EXPRESSION_COUNT"
  end

indices = if count == 0, do: [], else: 1..count

template =
  indices
  |> Enum.map_join("\n", fn index ->
    "<%= Map.get(assigns, :value_#{index}) %>"
  end)

module = Module.concat([DreamvmEexCompileProbe, "N#{count}"])
arguments = [if(count == 0, do: :_assigns, else: :assigns)]

quoted =
  quote do
    defmodule unquote(module) do
      require EEx
      EEx.function_from_string(:def, :render, unquote(template), unquote(arguments))
    end
  end

{compiled_us, modules} = :timer.tc(fn -> Code.compile_quoted(quoted) end)
compiled_modules = Enum.map(modules, &elem(&1, 0))

unless compiled_modules == [module] do
  raise "expected exactly #{inspect(module)}, compiled: #{inspect(compiled_modules)}"
end

assigns = Map.new(indices, fn index -> {String.to_atom("value_#{index}"), index} end)
rendered = apply(module, :render, [assigns])
expected = Enum.map_join(indices, "\n", &Integer.to_string/1)

unless rendered == expected do
  raise "render mismatch: expected #{inspect(expected)}, got: #{inspect(rendered)}"
end

rendered_sha256 =
  :sha256
  |> :crypto.hash(rendered)
  |> Base.encode16(case: :lower)

IO.puts(
  "expressions=#{count} module=#{inspect(module)} compiled_modules=#{length(modules)} " <>
    "rendered_bytes=#{byte_size(rendered)} rendered_sha256=#{rendered_sha256} " <>
    "compiled_us=#{compiled_us}"
)
