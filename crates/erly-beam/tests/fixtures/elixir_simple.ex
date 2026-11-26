# Reconstructed source for the committed `elixir_simple.beam` fixture.
#
# Reconstructed from the committed beam's Dbgi and Docs chunks (originally
# compiled by Elixir 1.19.4 on OTP 28; see its CInf chunk), which predates
# the toolchain pinned in mise.toml. Recompiling with the pinned Elixir
# yields different bytes; the committed artifact is the test input, and
# this file documents an equivalent compiler input. The module docstring
# below names the repository's earlier crate name because it reproduces
# the string baked into the committed beam's Docs chunk.
defmodule ElixirSimple do
  @moduledoc """
  A minimal Elixir module compiled for use as a real fixture in
  rizer-beam-format's test suite.
  """

  @doc "Adds two integers and returns the sum."
  @spec add(integer(), integer()) :: integer()
  def add(a, b), do: a + b

  @doc "Returns a greeting string."
  @spec greet(String.t()) :: String.t()
  def greet(name), do: "Hello, " <> to_string(name) <> "!"
end
