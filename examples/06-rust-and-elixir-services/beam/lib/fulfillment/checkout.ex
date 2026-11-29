defmodule Fulfillment.Checkout do
  @moduledoc """
  Order checkout, written in Elixir on top of the Rust inventory cache.

  The cache is an ordinary registered process, so this module uses
  `GenServer.call/2` exactly as it would for an Elixir GenServer.
  """
  alias Fulfillment.TaxPolicy

  @cache :inventory_cache

  @doc """
  Prices `quantity` units of `sku` for `region`, then reserves them.

  Returns `{:ok, %{remaining: n, subtotal_cents: s, tax_cents: t}}` or
  `{:error, reason}`. Nothing is reserved when pricing fails.
  """
  def place_order(sku, quantity, region) do
    with {:unit_price, price} <- GenServer.call(@cache, {:price, sku}),
         subtotal = price * quantity,
         {:ok, tax} <- tax(region, subtotal),
         {:reserved, remaining} <- GenServer.call(@cache, {:reserve, sku, quantity}) do
      {:ok, %{remaining: remaining, subtotal_cents: subtotal, tax_cents: tax}}
    else
      {:out_of_stock, available} -> {:error, {:out_of_stock, available}}
      :unknown_sku -> {:error, :unknown_sku}
      {:error, reason} -> {:error, reason}
    end
  end

  defp tax(region, subtotal) do
    {:ok, TaxPolicy.calculate(region, subtotal)}
  rescue
    ArgumentError -> {:error, {:no_tax_rate, region}}
  end

  @doc """
  Returns the catalog resource the cache shares. In Elixir it is an opaque
  reference to the Rust catalog; holding or sending it never copies the data.
  """
  def catalog do
    GenServer.call(@cache, :catalog)
  end

  @doc """
  Returns the cache's live state as a map. Fields marked
  `#[inspect(redact)]` in Rust show as `:"$redacted"`.
  """
  def cache_state do
    {:ok, state} = :dreamvm_native.inspect_state(Process.whereis(@cache))
    state
  end
end
