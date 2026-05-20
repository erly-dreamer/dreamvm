defmodule RizerElixirDbgiSample do
  @moduledoc "Sample module for rizer-elixir-dbgi fixture testing."

  # Module attributes (persisted)
  @vsn "1.0.0"

  # A struct definition
  @enforce_keys [:name]
  defstruct name: nil, value: 0, optional: nil

  # Types
  @type name_type :: String.t()
  @typep internal_type :: integer()
  @opaque token :: binary()

  @spec internal_count(internal_type()) :: non_neg_integer()
  defp internal_count(_n), do: 0

  # Specs
  @spec greet(String.t()) :: String.t()
  def greet(name) do
    "Hello, #{name}!"
  end

  @spec add(integer(), integer()) :: integer()
  def add(a, b) do
    a + b
  end

  @spec private_helper(term()) :: boolean()
  defp private_helper(_term), do: true

  # Macro definitions
  defmacro my_macro(x) do
    quote do
      unquote(x) * 2
    end
  end

  defmacrop private_macro(x) do
    quote do
      unquote(x) + 1
    end
  end

  # Multi-clause function
  def classify(0), do: :zero
  def classify(n) when n > 0, do: :positive
  def classify(_n), do: :negative

  # Callbacks
  @callback process(term()) :: {:ok, term()} | {:error, term()}
  @macrocallback transform(Macro.t()) :: Macro.t()

  def public_fn do
    :ok
  end
end
