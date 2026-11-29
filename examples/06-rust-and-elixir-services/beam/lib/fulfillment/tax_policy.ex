defmodule Fulfillment.TaxPolicy do
  @moduledoc """
  Regional sales tax rules, owned by the Elixir team.

  The Rust inventory cache calls `calculate/2` while pricing an order. Rates
  are in basis points (1/100 of a percent).
  """

  @rates_bp %{"US-CA" => 725, "DE" => 1_900, "UK" => 2_000}

  @doc """
  Returns the tax in cents on `subtotal_cents` for `region`.

  Raises `ArgumentError` for a region without a configured rate; the Rust
  caller receives that as `ImportError::Raised`.
  """
  def calculate(region, subtotal_cents) when is_integer(subtotal_cents) do
    case Map.fetch(@rates_bp, region) do
      {:ok, rate} -> div(subtotal_cents * rate + 5_000, 10_000)
      :error -> raise ArgumentError, "no tax rate for region #{inspect(region)}"
    end
  end
end
