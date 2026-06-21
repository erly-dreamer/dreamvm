defmodule Telemock.TelemetryTest do
  use ExUnit.Case, async: false

  alias Telemock.Checkout

  @event [:telemock, :checkout, :stop]

  setup do
    :ok = Telemock.Aggregator.reset()
    :ok
  end

  test "attach/execute delivers measurements + metadata to an ad-hoc handler" do
    me = self()
    ref = make_ref()
    id = {__MODULE__, ref}

    :ok =
      :telemetry.attach(
        id,
        @event,
        fn event, measurements, metadata, _config ->
          send(me, {:fired, event, measurements, metadata})
        end,
        nil
      )

    on_exit(fn -> :telemetry.detach(id) end)

    total = Checkout.run(3)
    assert total == 300

    assert_receive {:fired, @event, measurements, metadata}, 1_000
    assert measurements.total == 300
    assert measurements.qty == 3
    assert is_integer(measurements.duration)
    assert metadata.kind == :checkout
  end

  test "the app's Aggregator handler folds events into running totals" do
    assert Telemock.Aggregator.totals().count == 0

    assert Checkout.run(1) == 100
    assert Checkout.run(2) == 200
    assert Checkout.run(5) == 500

    # The handler forwards into the GenServer asynchronously; converge.
    totals = eventually(fn -> Telemock.Aggregator.totals() end, & &1.count == 3)

    assert totals.count == 3
    assert totals.sum == 800
    {meas, meta} = totals.last
    assert meas.qty == 5
    assert meta.kind == :checkout
  end

  test "detach stops delivery; later events are not seen" do
    me = self()
    id = {__MODULE__, :detach_probe}

    :ok =
      :telemetry.attach(id, @event, fn _e, m, _md, _c -> send(me, {:hit, m.qty}) end, nil)

    Checkout.run(7)
    assert_receive {:hit, 7}, 1_000

    :ok = :telemetry.detach(id)
    Checkout.run(9)
    refute_receive {:hit, 9}, 200
  end

  test "attach_many fans one handler across several events" do
    me = self()
    id = {__MODULE__, :many}
    a = [:telemock, :a]
    b = [:telemock, :b]

    :ok =
      :telemetry.attach_many(id, [a, b], fn e, m, _md, _c -> send(me, {:multi, e, m.n}) end, nil)

    on_exit(fn -> :telemetry.detach(id) end)

    :telemetry.execute(a, %{n: 1}, %{})
    :telemetry.execute(b, %{n: 2}, %{})

    assert_receive {:multi, ^a, 1}, 1_000
    assert_receive {:multi, ^b, 2}, 1_000
  end

  test "span/3 emits start and stop events with stop measurements" do
    me = self()
    id = {__MODULE__, :span}
    prefix = [:telemock, :work]

    :ok =
      :telemetry.attach_many(
        id,
        [prefix ++ [:start], prefix ++ [:stop]],
        fn e, m, _md, _c -> send(me, {:span, List.last(e), Map.keys(m) |> Enum.sort()}) end,
        nil
      )

    on_exit(fn -> :telemetry.detach(id) end)

    result =
      :telemetry.span(prefix, %{tag: :t}, fn ->
        {:done, %{extra: 1}}
      end)

    assert result == :done
    assert_receive {:span, :start, start_keys}, 1_000
    assert :system_time in start_keys
    assert_receive {:span, :stop, stop_keys}, 1_000
    assert :duration in stop_keys
  end

  defp eventually(fun, pred, tries \\ 50) do
    val = fun.()

    cond do
      pred.(val) -> val
      tries <= 0 -> val
      true ->
        Process.sleep(10)
        eventually(fun, pred, tries - 1)
    end
  end
end
