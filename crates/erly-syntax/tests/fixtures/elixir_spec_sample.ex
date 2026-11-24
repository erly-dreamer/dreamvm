defmodule ErlyElixirSpecSample do
  @moduledoc """
  Fixture for erly-elixir-spec cross-language differential oracle.

  Every @spec / @type / @typep / @opaque / @callback / @macrocallback kind
  is represented. The corresponding Erlang module (erly_elixir_spec_sample.erl)
  declares the same spec/type/callback content; the oracle asserts that
  erly-elixir-spec::parse and erly-spec::from_forms produce identical
  FunctionType / TypeExpr bodies for the shared declarations.
  """

  # --- Types ------------------------------------------------------------------

  @type plain_type :: integer()

  @type parameterised(a) :: {a, boolean()}

  @typep private_type :: atom()
  # private_type is referenced by a private @spec to prevent Elixir from
  # dropping it as unused from the :elixir_v1 Dbgi (compiler silently omits
  # truly-unused @typep -- see docs/process/upstream-footguns.md).

  @opaque opaque_type :: binary()

  # --- Specs ------------------------------------------------------------------

  @spec annotated_arg(x :: integer()) :: integer()
  def annotated_arg(x), do: x

  @spec simple_spec(integer()) :: boolean()
  def simple_spec(_x), do: true

  @spec bounded_spec(x) :: x when x: integer()
  def bounded_spec(x), do: x

  @spec multi_arg_spec(integer(), atom(), boolean()) :: {integer(), atom()}
  def multi_arg_spec(n, a, _b), do: {n, a}

  # Private helper whose @spec references private_type, keeping it in debug-info.
  @spec private_helper(private_type()) :: boolean()
  defp private_helper(_a), do: true

  # --- Callbacks --------------------------------------------------------------

  @callback callback_one(integer()) :: boolean()

  @callback callback_two(term(), term()) :: {:ok, term()} | {:error, term()}

  @macrocallback macro_callback(Macro.t()) :: Macro.t()

end
