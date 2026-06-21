defmodule Telemock.Pricing do
  @moduledoc """
  The "real" pricing implementation. Test code hot-swaps this module's
  bytecode at runtime (meck-style) to assert the mock is called, then
  restores it -- exercising `:code` load / purge / delete and the
  dispatch path's module-version handling.
  """

  @doc "Base price for a quantity, in cents."
  def quote(qty) when is_integer(qty) and qty >= 0 do
    qty * 100
  end

  @doc "Whether a discount applies. The real impl never discounts."
  def discount?(_qty), do: false
end
