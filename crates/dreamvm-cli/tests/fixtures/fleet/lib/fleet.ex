defmodule Fleet do
  @moduledoc """
  Top-level facade. Also exercises the `Fleet.Step.defstep/2` macro by
  defining two pipeline steps at compile time and a `pipeline/1` that runs
  them in sequence.
  """
  import Fleet.Step

  defstep Double, x do
    {:ok, x * 2}
  end

  defstep Increment, x do
    {:ok, x + 1}
  end

  @steps [Double, Increment]

  @doc "Run the compile-time-defined step pipeline over an integer input."
  def pipeline(input) do
    Enum.reduce_while(@steps, {:ok, input}, fn step, {:ok, acc} ->
      case step.run(acc) do
        {:ok, next} -> {:cont, {:ok, next}}
        {:error, _} = err -> {:halt, err}
      end
    end)
  end

  @doc "True once the config substrate finished its handle_continue load."
  def ready?, do: Fleet.Config.ready?()
end
