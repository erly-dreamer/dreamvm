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
             "Telemetry collector unavailable (host service is unavailable or exited)"

    assert row_ids(view) == ["checkout", "search", "edge"]

    {:ok, _} = Supervisor.restart_child(Pulse.Supervisor, :telemetry_collector)
    view |> form("#refresh") |> render_submit()
    assert_reply(view, %{"round" => 2})
    refute view |> element("#notice") |> render() =~ "unavailable"
  end

  test "a sample keeps the last eight requests and unknown services are ignored" do
    {:ok, view, _html} = live(build_conn(), "/")

    send(view.pid, {:sample, %{service: "billing", latency_ms: 999}})
    send(view.pid, {:sample, %{service: "checkout", latency_ms: 260}})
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

    send(view.pid, {:sample, %{service: "checkout", latency_ms: -1}})
    refute_push_event(view, "pulse-updated", %{"service" => "checkout"})
    after_sample = render(view)
    refute after_sample =~ ~s(height="-)
    assert after_sample == before
  end

  defp row_ids(view) do
    view
    |> render()
    |> LazyHTML.from_fragment()
    |> LazyHTML.query("#services tr")
    |> Enum.map(fn row -> row |> LazyHTML.attribute("id") |> hd() end)
  end
end
