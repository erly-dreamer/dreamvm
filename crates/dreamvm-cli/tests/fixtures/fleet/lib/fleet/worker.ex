defmodule Fleet.Worker do
  @moduledoc """
  A demand-spawned worker GenServer. Registers itself in the :unique
  `Fleet.Registry.Workers` under its job id, subscribes to the :duplicate
  `Fleet.Registry.Events` topic, and processes work via handle_call /
  handle_cast / handle_info (idle timeout). `terminate/2` bumps a metric so
  the supervision test can observe clean teardown. A `:boom` cast crashes the
  worker on purpose to drive the restart test at the DynamicSupervisor layer.
  """
  use GenServer, restart: :transient

  @idle_timeout 50

  def start_link(arg) do
    GenServer.start_link(__MODULE__, arg)
  end

  defp via(id), do: {:via, Registry, {Fleet.Registry.Workers, id}}

  @doc "Spawn a worker under the DynamicSupervisor and register it by job id."
  def spawn_for(%Fleet.Job{} = job) do
    DynamicSupervisor.start_child(Fleet.WorkerSup, {__MODULE__, job})
  end

  def whereis(id) do
    case Registry.lookup(Fleet.Registry.Workers, id) do
      [{pid, _}] -> pid
      [] -> nil
    end
  end

  def process(id) do
    GenServer.call(via(id), :process)
  end

  def state(id), do: GenServer.call(via(id), :state)
  def crash(id), do: GenServer.cast(via(id), :boom)

  @impl true
  def init(%Fleet.Job{id: id} = job) do
    {:ok, _} = Registry.register(Fleet.Registry.Workers, id, :worker)
    {:ok, _} = Registry.register(Fleet.Registry.Events, :all, id)
    Fleet.Metrics.bump(:jobs_started)
    {:ok, %{job: job, processed: 0}, @idle_timeout}
  end

  @impl true
  def handle_call(:process, _from, %{job: job, processed: n} = state) do
    cost = Fleet.Summable.cost(job)
    Fleet.Ledger.add(cost)
    Fleet.Metrics.bump(:jobs_done)
    {:reply, {:ok, cost}, %{state | processed: n + 1}, @idle_timeout}
  end

  def handle_call(:state, _from, state) do
    {:reply, state, state, @idle_timeout}
  end

  @impl true
  def handle_cast(:boom, _state) do
    Fleet.Metrics.bump(:jobs_crashed)
    raise "intentional worker crash"
  end

  @impl true
  def handle_info(:timeout, state) do
    # Idle: just keep waiting. Real apps might hibernate here.
    {:noreply, state, @idle_timeout}
  end

  @impl true
  def terminate(_reason, _state), do: :ok
end
