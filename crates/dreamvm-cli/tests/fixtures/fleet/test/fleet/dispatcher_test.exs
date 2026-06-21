defmodule Fleet.DispatcherTest do
  use ExUnit.Case, async: false

  setup do
    Fleet.Ledger.reset()

    on_exit(fn ->
      # Tear down any workers this test spawned.
      for {_, pid, _, _} <- Supervisor.which_children(Fleet.WorkerSup) do
        DynamicSupervisor.terminate_child(Fleet.WorkerSup, pid)
      end
    end)

    :ok
  end

  test "run_batch spawns workers, processes in parallel, totals cost" do
    jobs = for i <- 1..5, do: Fleet.Job.new({:batch, i}, i)
    total = Fleet.Dispatcher.run_batch(jobs)
    assert total == 1 + 2 + 3 + 4 + 5
    assert Fleet.Ledger.total() == 15

    # Each job got a uniquely-registered worker.
    assert Fleet.Worker.whereis({:batch, 3}) != nil
  end

  test "telemetry fires a metric event per processed job" do
    ref = make_ref()
    parent = self()

    :telemetry.attach(
      "test-jobs-done-#{inspect(ref)}",
      [:fleet, :metric, :jobs_done],
      fn event, measures, meta, _ ->
        send(parent, {:telemetry, event, measures, meta})
      end,
      nil
    )

    on_exit(fn -> :telemetry.detach("test-jobs-done-#{inspect(ref)}") end)

    {:ok, _} = Fleet.Worker.spawn_for(Fleet.Job.new(:tj, 7))
    assert {:ok, 7} = Fleet.Worker.process(:tj)

    assert_receive {:telemetry, [:fleet, :metric, :jobs_done], %{count: 1},
                    %{metric: :jobs_done}}
  end

  test "broadcast dispatches to every duplicate-registry subscriber" do
    for i <- 1..3, do: {:ok, _} = Fleet.Worker.spawn_for(Fleet.Job.new({:sub, i}, 1))

    n = Fleet.Dispatcher.broadcast(:ping)
    assert n == 3

    assert_receive {:event, {:sub, 1}, :ping}
    assert_receive {:event, {:sub, 2}, :ping}
    assert_receive {:event, {:sub, 3}, :ping}
  end
end
