defmodule Telemock.MockHelper do
  @moduledoc """
  meck-style runtime module replacement, implemented directly on the
  `:code` server so the fixture needs no external mock dependency. This
  is the same mechanism meck/Mox-with-passthrough use under the hood:
  compile a replacement module, purge the old code, load the new binary,
  then restore. It exercises:

    * `Code.compile_string/2` -> fresh bytecode for an existing module name
    * `:code.get_object_code/1` to capture the original beam bytes
    * `:code.purge/1` + `:code.delete/1` (current/old version handling)
    * `:code.load_binary/3` (runtime load, new module version)
    * dispatch picking up the swapped code on the next external call

  `with_mock/3` swaps `module` for the body in `source`, runs `fun`, and
  always restores the original -- even on failure.
  """

  @doc """
  Replace `module` with `source` (Elixir source defining the same module
  name), run `fun`, then restore the original bytecode.
  """
  def with_mock(module, source, fun) when is_atom(module) and is_binary(source) do
    original = capture(module)

    try do
      swap_to_source(module, source)
      fun.()
    after
      restore(module, original)
    end
  end

  defp capture(module) do
    # Ensure the original is loaded so its object code is available.
    _ = Code.ensure_loaded(module)

    case :code.get_object_code(module) do
      {^module, binary, filename} -> {:beam, binary, filename}
      :error -> :error
    end
  end

  defp swap_to_source(module, source) do
    # Compiling source that defines `module` purges + reloads it.
    [{^module, _binary}] = Code.compile_string(source)
    :ok
  end

  defp restore(module, {:beam, binary, filename}) do
    :code.purge(module)
    {:module, ^module} = :code.load_binary(module, filename, binary)
    :ok
  end

  defp restore(_module, :error), do: :ok
end
