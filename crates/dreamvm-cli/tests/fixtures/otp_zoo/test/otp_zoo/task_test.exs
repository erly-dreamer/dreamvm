defmodule OtpZoo.TaskTest do
  use ExUnit.Case, async: false

  alias OtpZoo.Worker

  test "Task.async/await computes off-process" do
    task = Task.async(fn -> Worker.slow_sum(1..100) end)
    assert Task.await(task) == 5050
  end

  test "Task.async_stream over a supervisor preserves order" do
    {:ok, sup} = Task.Supervisor.start_link()

    results =
      Task.Supervisor.async_stream(sup, 1..5, Worker, :square, [])
      |> Enum.map(fn {:ok, v} -> v end)

    assert results == [1, 4, 9, 16, 25]
  end

  @tag :skip_me
  test "this test is excluded by tag and must not run" do
    flunk("tag filtering is broken: an excluded test ran")
  end

  test "a plain process sends us a message we assert_receive" do
    me = self()
    spawn(fn -> send(me, {:hello, 42}) end)
    assert_receive {:hello, 42}, 1_000
    refute_receive {:hello, _}, 100
  end
end
