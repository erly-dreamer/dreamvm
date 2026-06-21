defmodule Fleet.Step do
  @moduledoc """
  A behaviour for pluggable pipeline steps plus a `defstep/2` macro that
  defines a conforming module from a single expression. Exercises Elixir
  behaviours (`@callback` / `@behaviour`) and quote/unquote macro hygiene.
  """

  @callback run(input :: term()) :: {:ok, term()} | {:error, term()}

  @doc """
  Define a module `name` implementing `Fleet.Step` whose `run/1` evaluates
  `body` with the input bound to `var`.

      defstep Double, x do
        {:ok, x * 2}
      end
  """
  defmacro defstep(name, var, do: body) do
    quote do
      defmodule unquote(name) do
        @behaviour Fleet.Step
        @impl true
        def run(unquote(var)) do
          unquote(body)
        end
      end
    end
  end
end
