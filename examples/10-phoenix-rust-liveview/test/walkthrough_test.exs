defmodule PulseWeb.WalkthroughTest do
  # `dreamvm run` runs this file. `Phoenix.LiveViewTest` is Phoenix's headless
  # browser: it starts a real LiveView process for the page and sends it the
  # same messages a browser would, without opening a port. Phoenix only allows
  # it inside ExUnit, so the walkthrough is a test that prints each step.
  use ExUnit.Case
  import Phoenix.ConnTest
  import Phoenix.LiveViewTest

  @endpoint PulseWeb.Endpoint

  setup do
    # Start from measurement round 1, whatever ran before.
    :ok = Supervisor.terminate_child(Pulse.Supervisor, :telemetry_collector)
    {:ok, _} = Supervisor.restart_child(Pulse.Supervisor, :telemetry_collector)
    :ok
  end

  test "walk through the Pulse dashboard" do
    # Step 1: mount. The Rust view subscribes to the "samples" topic, asks
    # TelemetryCollector for the current round, and renders one row per
    # service, with escaped names.
    {:ok, view, html} = live(build_conn(), "/")
    assert html =~ "&lt;edge &amp; auth&gt;"
    refute html =~ "<edge"
    assert services(view) == ["checkout-api", "search", "<edge & auth>"]
    bars = html |> LazyHTML.from_document() |> LazyHTML.query("svg rect") |> Enum.count()
    IO.puts("Step 1: mounted with #{inspect(services(view))}, #{bars} SVG bars")
    IO.puts(~s(        the name "<edge & auth>" reached the browser as &lt;edge &amp; auth&gt;))

    # Step 2: change the filter form (`phx-change`). Rust filters the rows
    # already on the page; the collector is not called.
    view |> form("#filter", status: "degraded") |> render_change()
    assert services(view) == ["<edge & auth>"]
    IO.puts("Step 2: filter degraded shows #{inspect(services(view))}")

    # Step 3: submit the refresh form (`phx-submit`). Rust calls the
    # collector, which closes round 1 and reports round 2.
    view |> form("#refresh") |> render_submit()
    assert_reply(view, %{"round" => 2})
    assert services(view) == ["checkout-api", "<edge & auth>"]
    IO.puts("Step 3: refreshed to round 2, degraded now #{inspect(services(view))}")

    # Step 4: another process broadcasts a new latency sample. Rust updates
    # the row and pushes a `pulse-updated` event to the browser.
    sample = {:sample, %{service: "search", latency_ms: 420}}
    :ok = Phoenix.PubSub.broadcast(Pulse.PubSub, "samples", sample)

    assert_push_event(
      view,
      "pulse-updated",
      %{"service" => "search", "status" => "degraded"} = event
    )

    assert services(view) == ["checkout-api", "search", "<edge & auth>"]
    IO.puts("Step 4: a 420 ms sample for search pushed pulse-updated #{inspect(event)}")
  end

  # The service names in the table, as the browser would display them.
  defp services(view) do
    view
    |> render()
    |> LazyHTML.from_fragment()
    |> LazyHTML.query("#services td.name")
    |> Enum.map(&LazyHTML.text/1)
  end
end
