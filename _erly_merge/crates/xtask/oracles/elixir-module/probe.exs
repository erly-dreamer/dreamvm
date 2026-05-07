# probe.exs -- Elixir side of the rizer-symbols Elixir-module oracle.
#
# Reads module name queries from stdin, one per line. Each line contains
# a dotted Elixir module name as it would appear in source (e.g. `Foo.Bar`
# or `Elixir.Foo.Bar`). Both forms are valid inputs -- the Elixir compiler
# treats `Foo.Bar` and `Elixir.Foo.Bar` as the same module; `Module.concat`
# is the canonical way to go from source form to BEAM atom.
#
# For each input line the script prints exactly one output line:
#
#   <input>\tok:<beam_atom>     on success
#   <input>\terror:<reason>     on failure
#
# The BEAM atom is the string Elixir uses for the actual atom on the BEAM,
# produced by `Atom.to_string(Module.concat([parts...]))`.
#
# The Rust side (`xtask gen-elixir-module-oracle`) feeds the curated
# input set to this script and assembles the committed oracle TOML.
# See ADR 0008 for the oracle discipline.

defmodule Probe do
  def run do
    IO.stream(:stdio, :line)
    |> Enum.each(&handle_line/1)
  end

  defp handle_line(line) do
    input = String.trim_trailing(line, "\n") |> String.trim_trailing("\r")

    if input == "" do
      :ok
    else
      result = probe(input)
      IO.puts("#{input}\t#{result}")
    end
  end

  defp probe(dotted) do
    # Split on "." to get the parts, then use Module.concat to go through
    # Elixir's canonical module-name machinery.
    parts = String.split(dotted, ".")

    try do
      atom = Module.concat(parts)
      beam_atom = Atom.to_string(atom)
      "ok:#{beam_atom}"
    rescue
      e ->
        reason = Exception.message(e)
        "error:#{reason}"
    end
  end
end

Probe.run()
