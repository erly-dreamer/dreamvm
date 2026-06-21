defmodule Fleet.Config do
  @moduledoc """
  Boot-time config loader. On `init` it returns `{:ok, state, {:continue, ...}}`
  so the heavy work (seeding :persistent_term + an ETS cache) runs in
  `handle_continue` after the process is registered -- the canonical
  handle_continue idiom. Owns a public ETS table used as a read-through cache.
  """
  use GenServer

  @table :fleet_config_cache
  @pt_key {__MODULE__, :settings}

  def start_link(opts) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  @doc "Look up a setting, hitting the ETS cache first."
  def get(key, default \\ nil) do
    case :ets.lookup(@table, key) do
      [{^key, value}] ->
        Fleet.Metrics.bump(:cache_hits)
        value

      [] ->
        Map.get(:persistent_term.get(@pt_key, %{}), key, default)
    end
  end

  @doc "Whether the deferred handle_continue work has completed."
  def ready? do
    GenServer.call(__MODULE__, :ready?)
  end

  @impl true
  def init(_opts) do
    {:ok, %{ready: false}, {:continue, :load}}
  end

  @impl true
  def handle_continue(:load, state) do
    settings = %{
      max_workers: 8,
      region: "local",
      retry_limit: 3
    }

    :persistent_term.put(@pt_key, settings)

    table =
      :ets.new(@table, [:named_table, :public, :set, read_concurrency: true])

    for {k, v} <- settings, do: :ets.insert(table, {k, v})

    {:noreply, %{state | ready: true}}
  end

  @impl true
  def handle_call(:ready?, _from, %{ready: ready} = state) do
    {:reply, ready, state}
  end
end
