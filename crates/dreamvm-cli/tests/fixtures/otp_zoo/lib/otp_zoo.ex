defmodule OtpZoo do
  @moduledoc """
  Top-level helpers for the OTP zoo.

  ## Examples

      iex> OtpZoo.double(21)
      42

      iex> OtpZoo.greet("Zaphod")
      "Hello, Zaphod"
  """

  @doc "Double an integer."
  def double(n) when is_integer(n), do: n * 2

  @doc "Greet by name."
  def greet(name) when is_binary(name), do: "Hello, " <> name
end
