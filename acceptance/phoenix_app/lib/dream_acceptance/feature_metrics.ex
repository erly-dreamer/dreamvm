defmodule DreamAcceptance.FeatureMetrics do
  @moduledoc """
  A tiny `Agent` that counts `[:dream_acceptance, :feature, :hit]` telemetry
  events, plus the boot-time `:telemetry.attach/4` that wires the handler.

  This is the acceptance app's proof that a real telemetry handler fires on a
  real request path: `FeatureController` emits the event, this handler
  increments the counter, and the controller reads `hits/0` back into the JSON
  response. The harness asserts the count is non-zero, which can only happen if
  the attach + execute + handler-dispatch path all work on DREAM the same as on
  C BEAM.
  """

  use Agent

  @event [:dream_acceptance, :feature, :hit]
  @handler_id "dream-acceptance-feature-metrics"

  def start_link(_opts) do
    {:ok, _} = result = Agent.start_link(fn -> 0 end, name: __MODULE__)

    # Attach the telemetry handler once, at boot. Detach first so a hot
    # reload / restart does not raise on a duplicate id.
    :telemetry.detach(@handler_id)

    :ok =
      :telemetry.attach(
        @handler_id,
        @event,
        &__MODULE__.handle_event/4,
        nil
      )

    result
  end

  def handle_event(@event, %{count: n}, _meta, _config) do
    Agent.update(__MODULE__, &(&1 + n))
  end

  def hits, do: Agent.get(__MODULE__, & &1)
end
