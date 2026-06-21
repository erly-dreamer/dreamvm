defmodule Telemock.ProcessTest do
  use ExUnit.Case, async: false

  alias Telemock.Checkout

  test "Task.async over the supervisor runs checkouts off-process" do
    results =
      Task.Supervisor.async_stream(Telemock.TaskSup, [1, 2, 3], fn q ->
        Checkout.run(q)
      end)
      |> Enum.map(fn {:ok, v} -> v end)

    assert results == [100, 200, 300]
  end

  test "monitor sees a normal DOWN after a checkout task finishes" do
    me = self()

    {:ok, pid} =
      Task.Supervisor.start_child(Telemock.TaskSup, fn ->
        # Block until the parent has set up its monitor, so the DOWN
        # reason is deterministically :normal (not :noproc from a race).
        receive do
          :go -> :ok
        after
          1_000 -> :ok
        end

        _ = Checkout.run(2)
        send(me, :ran)
      end)

    ref = Process.monitor(pid)
    send(pid, :go)
    assert_receive :ran, 1_000
    assert_receive {:DOWN, ^ref, :process, ^pid, :normal}, 1_000
  end

  test "a linked process crash propagates an EXIT to a trapping parent" do
    Process.flag(:trap_exit, true)

    pid = spawn_link(fn -> exit(:kaboom) end)
    assert_receive {:EXIT, ^pid, :kaboom}, 1_000
  after
    Process.flag(:trap_exit, false)
  end

  test "Registry duplicate keys dispatch to all registered subscribers" do
    me = self()

    pids =
      for n <- 1..3 do
        spawn(fn ->
          {:ok, _} = Registry.register(Telemock.PubSub, :events, n)
          send(me, {:ready, n})

          receive do
            {:ping, from} -> send(from, {:pong, n})
          after
            1_000 -> :ok
          end
        end)
      end

    for _ <- 1..3, do: assert_receive({:ready, _}, 1_000)

    Registry.dispatch(Telemock.PubSub, :events, fn entries ->
      for {pid, _n} <- entries, do: send(pid, {:ping, me})
    end)

    got = for _ <- 1..3, do: (assert_receive {:pong, n}, 1_000; n)
    assert Enum.sort(got) == [1, 2, 3]

    for pid <- pids, do: Process.exit(pid, :kill)
  end

  test "GenServer call/cast/info round-trips on the Aggregator" do
    :ok = Telemock.Aggregator.reset()
    assert Telemock.Aggregator.totals().count == 0

    # cast path: an event flows through telemetry -> handler -> info -> state
    Checkout.run(4)

    totals =
      Enum.reduce_while(1..50, nil, fn _, _ ->
        t = Telemock.Aggregator.totals()
        if t.count == 1, do: {:halt, t}, else: (Process.sleep(10); {:cont, t})
      end)

    assert totals.count == 1
    assert totals.sum == 400
  end
end
