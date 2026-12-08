defmodule Fulfillment.TaxPolicy do
  @moduledoc """
  The next version of `Fulfillment.TaxPolicy`, with Germany's rate raised to
  20%. Mix does not compile this directory; Step 4 of the walkthrough compiles
  this file into the running program to replace the loaded module.
  """

  @rates_bp %{"US-CA" => 725, "DE" => 2_000, "UK" => 2_000}

  def calculate!(region, subtotal_cents) when is_integer(subtotal_cents) do
    case Map.fetch(@rates_bp, region) do
      {:ok, rate} -> div(subtotal_cents * rate + 5_000, 10_000)
      :error -> raise ArgumentError, "no tax rate for region #{inspect(region)}"
    end
  end
end
