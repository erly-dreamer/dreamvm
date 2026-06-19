defmodule DreamAcceptance.WorkTable do
  @moduledoc """
  Owns the named public ETS table `:dream_acceptance_work` for the
  Phase-0.5 mixed-workload endpoint (`GET /api/work`, `FeatureController.work/2`).

  The table is created at app boot (it lives in this `GenServer`'s process so
  it survives for the app lifetime), seeded with a single `{:counter, 0}` row.
  `FeatureController.work/2` puts the ETS write/update/read path on the request
  path via `seed_and_bump/2`.

  ## Determinism (read this before changing the request response shape)

  A free-running monotonic counter would make the response depend on call
  order, so the same `GET /api/work?n=..&size=..` would NOT be byte-identical
  across the DREAM and C BEAM daemons (the differential discipline). To stay
  per-request-deterministic, `seed_and_bump/2` *resets* the counter to `seed`
  and then `:ets.update_counter/3`-increments it by `delta`, returning
  `seed + delta`. That exercises the same write + update_counter + read path
  on every request, but the value is a pure function of the request params --
  byte-identical on both VMs regardless of how many times the endpoint was hit.
  """

  use GenServer

  @table :dream_acceptance_work

  def start_link(_opts), do: GenServer.start_link(__MODULE__, :ok, name: __MODULE__)

  @impl true
  def init(:ok) do
    # `:public` so the request process can read/write directly (no GenServer
    # round-trip on the hot path); the table is owned by this long-lived
    # process so it is not garbage-collected mid-app.
    @table = :ets.new(@table, [:named_table, :public, :set])
    :ets.insert(@table, {:counter, 0})
    {:ok, :ok}
  end

  @doc """
  Reset the counter to `seed`, then atomically increment it by `delta` and
  return the resulting value (`seed + delta`). Per-request-deterministic --
  see the module doc on the determinism contract.
  """
  @spec seed_and_bump(integer(), integer()) :: integer()
  def seed_and_bump(seed, delta) do
    :ets.insert(@table, {:counter, seed})
    :ets.update_counter(@table, :counter, {2, delta})
  end
end
