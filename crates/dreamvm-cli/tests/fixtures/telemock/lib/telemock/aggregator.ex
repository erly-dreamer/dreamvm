defmodule Telemock.Aggregator do
  @moduledoc """
  A GenServer that attaches a `:telemetry` handler at init and folds every
  `[:telemock, :checkout, :stop]` event into running totals. Exercises the
  telemetry handler table (ETS) + dispatch into a stateful process via the
  handler's `send`, plus GenServer call/cast/info.
  """
  use GenServer

  @event [:telemock, :checkout, :stop]

  def start_link(opts) do
    name = Keyword.fetch!(opts, :name)
    GenServer.start_link(__MODULE__, name, name: name)
  end

  def totals(server \\ __MODULE__), do: GenServer.call(server, :totals)

  def reset(server \\ __MODULE__), do: GenServer.call(server, :reset)

  @impl true
  def init(name) do
    handler_id = {__MODULE__, name}

    :ok =
      :telemetry.attach(
        handler_id,
        @event,
        &__MODULE__.handle_event/4,
        self()
      )

    {:ok, %{handler_id: handler_id, count: 0, sum: 0, last: nil}}
  end

  # Telemetry invokes this in the *caller's* process; we forward to the
  # aggregator GenServer so state mutation stays serialized.
  def handle_event(@event, measurements, metadata, server_pid) do
    send(server_pid, {:telemetry, measurements, metadata})
    :ok
  end

  @impl true
  def handle_info({:telemetry, measurements, metadata}, state) do
    state = %{
      state
      | count: state.count + 1,
        sum: state.sum + measurements.total,
        last: {measurements, metadata}
    }

    {:noreply, state}
  end

  @impl true
  def handle_call(:totals, _from, state) do
    {:reply, %{count: state.count, sum: state.sum, last: state.last}, state}
  end

  @impl true
  def handle_call(:reset, _from, state) do
    {:reply, :ok, %{state | count: 0, sum: 0, last: nil}}
  end

  @impl true
  def terminate(_reason, state) do
    :telemetry.detach(state.handler_id)
    :ok
  end
end
