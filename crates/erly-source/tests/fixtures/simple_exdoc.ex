defmodule SimpleExdoc do
  @moduledoc "A simple module for testing the ExDoc scanner."

  @typedoc "A positive integer."
  @type positive_integer :: pos_integer()

  @doc "Returns the input unchanged."
  @spec identity(term()) :: term()
  def identity(x), do: x
end
