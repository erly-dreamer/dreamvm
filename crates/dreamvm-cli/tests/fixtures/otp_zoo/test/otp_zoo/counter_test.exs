defmodule OtpZoo.CounterTest do
  use ExUnit.Case, async: false

  alias OtpZoo.Counter

  setup do
    # start_supervised! ties the server lifecycle to the test process.
    server = start_supervised!({Counter, name: nil, start: 10})
    on_exit(fn -> :ok end)
    %{server: server}
  end

  test "handle_call returns synchronous value", %{server: server} do
    assert Counter.value(server) == 10
  end

  test "handle_cast bumps asynchronously and ETS-backed history tracks it", %{server: server} do
    Counter.bump(server, 5)
    Counter.bump(server, 2)
    # cast is async; a sync call flushes the mailbox ordering.
    assert Counter.value(server) == 17
    assert Counter.history(server) == [10, 15, 17]
  end

  test "handle_info round-trips a self-send via reply", %{server: server} do
    assert Counter.ping(server) == :pong
  end

  test "handle_continue created the ETS table before first call", %{server: server} do
    # If the continue did not run, history would crash on a nil table.
    assert Counter.history(server) == [10]
  end
end
