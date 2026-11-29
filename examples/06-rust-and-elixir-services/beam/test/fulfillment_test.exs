defmodule FulfillmentTest do
  # The tests share the one supervised cache, so they run one at a time.
  use ExUnit.Case, async: false

  alias Fulfillment.Checkout

  # Restart the Rust cache through its supervisor so every test starts from
  # the initial stock.
  setup do
    :ok = Supervisor.terminate_child(Fulfillment.Supervisor, :inventory_cache)
    {:ok, _pid} = Supervisor.restart_child(Fulfillment.Supervisor, :inventory_cache)
    :ok
  end

  test "an order reserves stock in Rust and is taxed by Elixir's TaxPolicy" do
    assert Checkout.place_order("mug", 2, "US-CA") ==
             {:ok, %{remaining: 3, subtotal_cents: 2_400, tax_cents: 174}}

    assert Checkout.place_order("mug", 3, "DE") ==
             {:ok, %{remaining: 0, subtotal_cents: 3_600, tax_cents: 684}}
  end

  test "the cache refuses orders it cannot fill" do
    assert Checkout.place_order("poster", 3, "UK") == {:error, {:out_of_stock, 2}}
    assert Checkout.place_order("lamp", 1, "UK") == {:error, :unknown_sku}
  end

  test "a TaxPolicy raise inside the Rust call becomes a reply, not a crash" do
    pid = Process.whereis(:inventory_cache)
    assert Checkout.place_order("tote", 1, "Atlantis") == {:error, {:no_tax_rate, "Atlantis"}}
    assert Process.whereis(:inventory_cache) == pid
    # Nothing was reserved.
    assert Checkout.cache_state().reservations == 0
  end

  test "inspect_state shows the Rust fields and redacts the API key" do
    {:ok, _} = Checkout.place_order("tote", 4, "UK")

    assert Checkout.cache_state() == %{
             available: %{"mug" => 5, "poster" => 2, "tote" => 6},
             reservations: 1,
             warehouse_api_key: :"$redacted"
           }
  end

  test "the catalog reaches Elixir as an opaque reference" do
    assert is_reference(Checkout.catalog())
  end

  test "the supervisor restarts the Rust cache under the same name" do
    old = Process.whereis(:inventory_cache)
    {:ok, _} = Checkout.place_order("mug", 1, "UK")

    :ok = Supervisor.terminate_child(Fulfillment.Supervisor, :inventory_cache)
    refute Process.alive?(old)
    {:ok, new} = Supervisor.restart_child(Fulfillment.Supervisor, :inventory_cache)

    assert Process.whereis(:inventory_cache) == new
    assert Checkout.cache_state().reservations == 0
  end
end
