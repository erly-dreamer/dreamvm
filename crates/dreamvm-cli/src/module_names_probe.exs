# Reports the modules that Elixir source files declare, as `[[file, module]]`.
#
# The files are the command-line arguments. Elixir parses them, so a
# `defmodule` in a comment, string, or documentation example does not count.
# Nothing is compiled. A file that does not parse declares nothing; Mix reports
# its error.
report = System.fetch_env!("DREAMVM_PROBE_REPORT")

defmodule DreamVM.ModuleNamesProbe do
  def declared({kind, _, [name | body]}, outer) when kind in [:defmodule, :defprotocol] do
    case module(name, outer) do
      nil -> declared(body, outer)
      module -> [module | declared(body, module)]
    end
  end

  # Code a macro returns is not a declaration here.
  def declared({:quote, _, _}, _), do: []
  def declared({call, _, args}, outer), do: declared(call, outer) ++ declared(args, outer)
  def declared({left, right}, outer), do: declared(left, outer) ++ declared(right, outer)
  def declared(list, outer) when is_list(list), do: Enum.flat_map(list, &declared(&1, outer))
  def declared(_, _), do: []

  defp module(name, _) when is_atom(name), do: name
  defp module({:__aliases__, _, [:"Elixir" | _] = parts}, _), do: concat(parts)
  defp module({:__aliases__, _, [{:__MODULE__, _, _} | parts]}, outer), do: concat([outer | parts])
  defp module({:__aliases__, _, parts}, outer), do: concat([outer | parts])
  defp module(_, _), do: nil

  defp concat(parts), do: if(Enum.all?(parts, &is_atom/1), do: Module.concat(parts))
end

modules =
  for file <- System.argv(),
      {:ok, source} <- [File.read(file)],
      {:ok, ast} <- [Code.string_to_quoted(source, emit_warnings: false)],
      module <- DreamVM.ModuleNamesProbe.declared(ast, nil),
      do: [file, Atom.to_string(module)]

File.write!(report, JSON.encode!(modules))
