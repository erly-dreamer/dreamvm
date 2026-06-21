defmodule Fleet.SupervisionTest do
  use ExUnit.Case, async: false

  test "a crashing worker is restarted by the DynamicSupervisor with reset state" do
    job = Fleet.Job.new(:crashy, 4)
    {:ok, pid1} = Fleet.Worker.spawn_for(job)

    # Process one unit so the worker carries non-zero state.
    assert {:ok, 4} = Fleet.Worker.process(:crashy)
    assert %{processed: 1} = Fleet.Worker.state(:crashy)

    # Crash it and wait for the supervisor to restart under the same name.
    ref = Process.monitor(pid1)

    # Silence the SASL crash report this intentional kill emits.
    Process.flag(:trap_exit, true)

    pre = Fleet.Metrics.value(:jobs_crashed)
    Fleet.Worker.crash(:crashy)
    assert_receive {:DOWN, ^ref, :process, ^pid1, _reason}, 1_000

    # :transient + a non-normal exit means the DynamicSupervisor restarts it.
    pid2 = wait_for_restart(:crashy, pid1)
    assert pid2 != pid1
    assert Process.alive?(pid2)

    # State reset: the new incarnation starts from processed: 0.
    assert %{processed: 0} = Fleet.Worker.state(:crashy)
    assert Fleet.Metrics.value(:jobs_crashed) == pre + 1

    DynamicSupervisor.terminate_child(Fleet.WorkerSup, pid2)
  end

  test "rest_for_one restarts only the children started after the casualty" do
    sup_pid = Process.whereis(Fleet.Supervisor)
    ledger_before = Process.whereis(Fleet.Ledger)
    registry_before = Process.whereis(Fleet.Registry.Workers)

    # Kill the :unique Registry (child #2). Under rest_for_one, every child
    # started AFTER it (Events registry, Ledger, WorkerSup, TaskSup) restarts;
    # Config (child #1) does not.
    config_before = Process.whereis(Fleet.Config)
    Process.exit(registry_before, :kill)

    # Let the supervisor react.
    wait_until(fn ->
      reg = Process.whereis(Fleet.Registry.Workers)
      reg != nil and reg != registry_before
    end)

    config_after = Process.whereis(Fleet.Config)
    ledger_after = Process.whereis(Fleet.Ledger)

    # Config (earlier sibling) untouched; Ledger (later sibling) restarted.
    assert config_after == config_before
    assert ledger_after != ledger_before
    assert Process.alive?(sup_pid)
  end

  test "graceful shutdown of a worker runs terminate and deregisters" do
    {:ok, pid} = Fleet.Worker.spawn_for(Fleet.Job.new(:graceful, 1))
    assert Fleet.Worker.whereis(:graceful) == pid

    ref = Process.monitor(pid)
    :ok = DynamicSupervisor.terminate_child(Fleet.WorkerSup, pid)
    assert_receive {:DOWN, ^ref, :process, ^pid, _}, 1_000

    # Registry entries are monitor-cleaned on owner death.
    wait_until(fn -> Fleet.Worker.whereis(:graceful) == nil end)
    assert Fleet.Worker.whereis(:graceful) == nil
  end

  defp wait_for_restart(id, old_pid) do
    wait_until(fn ->
      case Fleet.Worker.whereis(id) do
        nil -> false
        ^old_pid -> false
        _pid -> true
      end
    end)

    Fleet.Worker.whereis(id)
  end

  defp wait_until(fun, tries \\ 100) do
    cond do
      tries <= 0 -> flunk("condition never became true")
      fun.() -> :ok
      true ->
        Process.sleep(10)
        wait_until(fun, tries - 1)
    end
  end
end
