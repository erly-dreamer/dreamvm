defmodule PulseWeb.PulseLiveTest do
  # Checks the details the walkthrough moves past quickly: plain HTTP
  # rendering, filtering both ways, collector failures, and ignored samples.
  use ExUnit.Case
  import Phoenix.ConnTest
  import Phoenix.LiveViewTest

  @endpoint PulseWeb.Endpoint

  setup do
    # Every test starts from measurement round 1.
    :ok = Supervisor.terminate_child(Pulse.Supervisor, :telemetry_collector)
    {:ok, _} = Supervisor.restart_child(Pulse.Supervisor, :telemetry_collector)
    :ok
  end

  test "a plain HTTP request gets the full page with escaped names and sparklines" do
    html = build_conn() |> get("/") |> html_response(200)
    document = LazyHTML.from_document(html)

    assert html =~ "<td class=\"name\">&lt;edge &amp; auth&gt;</td>"
    refute html =~ "<edge & auth>"
    assert document |> LazyHTML.query("#services tr") |> Enum.count() == 3
    assert document |> LazyHTML.query("#edge svg rect") |> Enum.count() == 8
    assert document |> LazyHTML.query("#edge td.degraded") |> Enum.count() == 1

    [first_bar | _] = document |> LazyHTML.query("#edge rect title") |> Enum.to_list()
    assert LazyHTML.text(first_bar) == "180 ms"
  end

  test "only the connected page subscribes to samples" do
    # `get/2` renders the page inside this test process, so a subscription
    # made by that render would deliver the broadcast here.
    build_conn() |> get("/") |> html_response(200)
    {:ok, view, _html} = live(build_conn(), "/")

    broadcast_sample("search", 420)
    assert_push_event(view, "pulse-updated", %{"service" => "search", "p99_ms" => 420})
    refute_received {:sample, _}
  end

  test "the filter hides and restores rows without calling the collector" do
    {:ok, view, _html} = live(build_conn(), "/")

    view |> form("#filter", status: "healthy") |> render_change()
    assert row_ids(view) == ["checkout", "search"]
    assert view |> element("#filter-label") |> render() =~ "healthy"

    view |> form("#filter", status: "all") |> render_change()
    assert row_ids(view) == ["checkout", "search", "edge"]
    assert view |> element("#round") |> render() =~ ">1<"
  end

  test "a refresh while the collector is down keeps the page and says why" do
    {:ok, view, _html} = live(build_conn(), "/")
    :ok = Supervisor.terminate_child(Pulse.Supervisor, :telemetry_collector)

    view |> form("#refresh") |> render_submit()
    assert_reply(view, %{"round" => 1})

    assert view |> element("#notice") |> render() =~
             "Telemetry collector unavailable (process call error: server is down: noproc)"

    assert row_ids(view) == ["checkout", "search", "edge"]

    {:ok, _} = Supervisor.restart_child(Pulse.Supervisor, :telemetry_collector)
    view |> form("#refresh") |> render_submit()
    assert_reply(view, %{"round" => 2})
    refute view |> element("#notice") |> render() =~ "unavailable"
  end

  test "a sample keeps the last eight requests and unknown services are ignored" do
    {:ok, view, _html} = live(build_conn(), "/")

    broadcast_sample("billing", 999)
    broadcast_sample("checkout", 260)
    assert_push_event(view, "pulse-updated", %{"service" => "checkout", "p99_ms" => 260})
    refute_push_event(view, "pulse-updated", %{"service" => "billing"})

    titles =
      view |> render() |> LazyHTML.from_fragment() |> LazyHTML.query("#checkout rect title")

    labels = Enum.map(titles, &LazyHTML.text/1)
    assert length(labels) == 8
    assert List.first(labels) == "95 ms"
    assert List.last(labels) == "260 ms"
  end

  test "a negative latency sample is ignored" do
    {:ok, view, _html} = live(build_conn(), "/")
    before = render(view)

    broadcast_sample("checkout", -1)
    refute_push_event(view, "pulse-updated", %{"service" => "checkout"})
    after_sample = render(view)
    refute after_sample =~ ~s(height="-)
    assert after_sample == before
  end

  defp broadcast_sample(service, latency_ms) do
    sample = {:sample, %{service: service, latency_ms: latency_ms}}
    :ok = Phoenix.PubSub.broadcast(Pulse.PubSub, "samples", sample)
  end

  defp row_ids(view) do
    view
    |> render()
    |> LazyHTML.from_fragment()
    |> LazyHTML.query("#services tr")
    |> Enum.map(fn row -> row |> LazyHTML.attribute("id") |> hd() end)
  end
end
