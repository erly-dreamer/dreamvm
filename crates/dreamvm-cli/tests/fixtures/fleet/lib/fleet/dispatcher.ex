defmodule Fleet.Dispatcher do
  @moduledoc """
  The app's public work API: turns a batch of `Fleet.Job`s into spawned
  workers, processes them in parallel via `Task.Supervisor.async_stream`,
  and fans an event out to all subscribers via `Registry.dispatch` on the
  :duplicate registry.
  """

  @doc "Spawn a worker per job, process each in parallel, return the total cost."
  def run_batch(jobs) when is_list(jobs) do
    for job <- jobs do
      {:ok, _pid} = Fleet.Worker.spawn_for(job)
    end

    results =
      Fleet.TaskSup
      |> Task.Supervisor.async_stream(
        jobs,
        fn job -> Fleet.Worker.process(job.id) end,
        ordered: true,
        timeout: 5_000
      )
      |> Enum.map(fn {:ok, {:ok, cost}} -> cost end)

    Enum.sum(results)
  end

  @doc """
  Broadcast `msg` to every subscriber of the :duplicate events registry.
  Returns the number of subscribers notified.
  """
  def broadcast(msg) do
    parent = self()

    Registry.dispatch(Fleet.Registry.Events, :all, fn entries ->
      for {_pid, worker_id} <- entries do
        send(parent, {:event, worker_id, msg})
      end
    end)

    Registry.lookup(Fleet.Registry.Events, :all) |> length()
  end

  @doc "Total cost of a heterogeneous list through the Summable protocol."
  def total_cost(items), do: Fleet.Summable.Util.sum(items)
end
