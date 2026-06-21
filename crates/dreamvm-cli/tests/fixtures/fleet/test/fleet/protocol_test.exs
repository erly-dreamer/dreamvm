defmodule Fleet.ProtocolTest do
  use ExUnit.Case, async: true

  test "Summable protocol totals a heterogeneous list" do
    job = Fleet.Job.new(:a, 5)
    assert Fleet.Dispatcher.total_cost([job, 10, 2.5]) == 17.5
  end

  test "enforced struct keys raise without :id and :weight" do
    assert_raise ArgumentError, fn ->
      struct!(Fleet.Job, payload: %{})
    end
  end

  test "defstep macro produced a conforming Fleet.Step pipeline" do
    # (3 * 2) + 1 = 7
    assert Fleet.pipeline(3) == {:ok, 7}
    assert Fleet.Step in (Fleet.Double.module_info(:attributes)[:behaviour] || [])
  end
end
