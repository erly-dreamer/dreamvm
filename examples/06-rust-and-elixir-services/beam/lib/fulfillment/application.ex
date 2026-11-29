defmodule Fulfillment.Application do
  @moduledoc """
  Starts the fulfillment supervision tree.

  The only child is the Rust inventory cache. `:dreamvm_native.spawn_link/3`
  starts the Rust service type registered as `:inventory_cache`, links it to
  the supervisor, and registers it under the name `:inventory_cache`, so it
  restarts like any other supervised child. It returns `{:ok, pid}` like a
  GenServer's `start_link`.
  """
  use Application

  # Units on hand per SKU when the cache starts.
  @initial_stock [{"mug", 5}, {"poster", 2}, {"tote", 10}]

  @impl true
  def start(_type, _args) do
    init = {@initial_stock, "wh_live_7f3a9c"}

    children = [
      %{
        id: :inventory_cache,
        start: {:dreamvm_native, :spawn_link, [:inventory_cache, init, :inventory_cache]}
      }
    ]

    Supervisor.start_link(children, strategy: :one_for_one, name: Fulfillment.Supervisor)
  end
end
