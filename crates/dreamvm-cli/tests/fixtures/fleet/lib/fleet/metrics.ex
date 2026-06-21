defmodule Fleet.Metrics do
  @moduledoc """
  Lock-free counters for app-wide metrics, backed by `:counters`, plus the
  `:telemetry` event surface. The counters array is published into
  `:persistent_term` so any process can bump a metric without a GenServer
  round-trip.
  """

  @pt_key {__MODULE__, :counters}
  @size 4

  # Stable counter slots.
  def slot(:jobs_started), do: 1
  def slot(:jobs_done), do: 2
  def slot(:jobs_crashed), do: 3
  def slot(:cache_hits), do: 4

  @doc "Allocate the counters array and stash it in :persistent_term. Idempotent."
  def init do
    case :persistent_term.get(@pt_key, :undefined) do
      :undefined ->
        ref = :counters.new(@size, [:write_concurrency])
        :persistent_term.put(@pt_key, ref)
        :ok

      _ref ->
        :ok
    end
  end

  defp ref, do: :persistent_term.get(@pt_key)

  @doc "Bump `name` by 1 and emit a `[:fleet, :metric, name]` telemetry event."
  def bump(name) do
    :counters.add(ref(), slot(name), 1)

    :telemetry.execute(
      [:fleet, :metric, name],
      %{count: 1},
      %{metric: name}
    )

    :ok
  end

  @doc "Read the current value of a counter slot."
  def value(name), do: :counters.get(ref(), slot(name))
end
