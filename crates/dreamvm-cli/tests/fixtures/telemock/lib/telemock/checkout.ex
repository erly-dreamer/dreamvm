defmodule Telemock.Checkout do
  @moduledoc """
  Drives a checkout, calling `Telemock.Pricing` and emitting telemetry
  around the work. The pricing call is an *external* module call so a
  runtime hot-swap of `Telemock.Pricing` is observed here -- the same
  late-binding dispatch meck relies on.
  """

  @event [:telemock, :checkout, :stop]

  def run(qty) do
    start = System.monotonic_time()
    base = Telemock.Pricing.quote(qty)

    total =
      if Telemock.Pricing.discount?(qty) do
        div(base * 9, 10)
      else
        base
      end

    duration = System.monotonic_time() - start

    :telemetry.execute(
      @event,
      %{duration: duration, total: total, qty: qty},
      %{kind: :checkout}
    )

    total
  end
end
