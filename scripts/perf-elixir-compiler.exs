count =
  case System.argv() do
    [value] -> String.to_integer(value)
    _ -> raise "usage: perf-elixir-compiler.exs EXPRESSION_COUNT"
  end

template =
  1..count
  |> Enum.map_join("\n", fn index ->
    "<%= Map.get(assigns, :value_#{index}) %>"
  end)

module = Module.concat([DreamvmEexCompileProbe, "N#{count}"])

quoted =
  quote do
    defmodule unquote(module) do
      require EEx
      EEx.function_from_string(:def, :render, unquote(template), [:assigns])
    end
  end

{compiled_us, _modules} = :timer.tc(fn -> Code.compile_quoted(quoted) end)
IO.puts("expressions=#{count} compiled_us=#{compiled_us}")
