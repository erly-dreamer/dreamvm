defmodule DreamAcceptanceWeb.FeatureController do
  @moduledoc """
  Plain Phoenix controller actions used by the acceptance suite.

  The endpoints cover JSON parsing and encoding, Telemetry, tasks, calendar
  values, ETS, and a bounded mixed workload without requiring a database or
  another service.
  """

  use Phoenix.Controller, formats: [:json]

  import Plug.Conn

  @telemetry_event [:dream_acceptance, :feature, :hit]

  def show(conn, _params) do
    :telemetry.execute(@telemetry_event, %{count: 1}, %{from: :show})

    # Task round-trip: compute the sum off-process.
    task = Task.async(fn -> Enum.sum(1..100) end)
    sum = Task.await(task, 5_000)

    now = DateTime.utc_now()

    payload = %{
      "ok" => true,
      "task_sum" => sum,
      "telemetry_hits" => DreamAcceptance.FeatureMetrics.hits(),
      # DateTime/Calendar: year is stable to assert on; iso8601 proves
      # the formatter path.
      "year" => now.year,
      "iso8601_len" => String.length(DateTime.to_iso8601(now)),
      "nested" => %{"list" => [1, 2, 3], "map" => %{"a" => "b"}}
    }

    conn
    |> put_status(200)
    |> json(payload)
  end

  @doc false
  def reload(conn, _params) do
    # The development acceptance test supplies this module from a temporary
    # source directory. Calling it dynamically keeps the production fixture
    # independent of the test-only module while still sending the request
    # through Phoenix.CodeReloader first.
    snapshot = apply(DreamAcceptance.ReloadProbe, :snapshot, [])

    conn
    |> put_status(200)
    |> json(snapshot)
  end

  @doc """
  Raises deliberately so the suite can verify that a controller crash becomes
  a 500 response without stopping the listener.
  """
  def boom(_conn, _params) do
    raise "deliberate acceptance crash"
  end

  @doc """
  Runs the bounded mixed workload at `GET /api/work?n=<n>&size=<k>`.

  One request combines a small recursive computation, short-lived map
  allocation, JSON encoding, and an ETS update. The response returns the
  encoded frame's size and digest instead of the frame itself, which keeps it
  compact. Both inputs are clamped to `1..10_000`, and the same inputs produce
  the same response regardless of earlier requests.
  """
  def work(conn, params) do
    n = clamp_param(params["n"], 64)
    size = clamp_param(params["size"], 4)

    compute = compute_kernel(n)
    gc_count = gc_churn(n)

    frame = build_frame(size)
    frame_json = Jason.encode!(frame)
    frame_bytes = byte_size(frame_json)
    frame_digest = :erlang.phash2(frame_json)

    ets_value = DreamAcceptance.WorkTable.seed_and_bump(n, size)

    payload = %{
      "ok" => true,
      "n" => n,
      "size" => size,
      "compute" => compute,
      "gc_count" => gc_count,
      "frame_bytes" => frame_bytes,
      "frame_digest" => frame_digest,
      "ets_value" => ets_value
    }

    conn
    |> put_status(200)
    |> json(payload)
  end

  # Missing and invalid values use the endpoint default. Valid values are
  # clamped so one request cannot create unbounded work.
  defp clamp_param(nil, default), do: default

  defp clamp_param(raw, default) when is_binary(raw) do
    case Integer.parse(raw) do
      {v, _rest} -> v |> max(1) |> min(10_000)
      :error -> default
    end
  end

  # A deliberately small recursive kernel keeps interpreted reductions on the
  # path without dominating the JSON and allocation work.
  defp compute_kernel(n), do: compute_kernel(n, 0)
  defp compute_kernel(0, acc), do: acc
  defp compute_kernel(i, acc), do: compute_kernel(i - 1, acc + rem(i * i, 97))

  # Build and discard a list of small maps to exercise short-lived allocation.
  defp gc_churn(n) do
    1..n
    |> Enum.map(fn i -> %{"i" => i, "sq" => i * i, "tag" => "row"} end)
    |> length()
  end

  # The nested rows make JSON work grow predictably with `size`.
  defp build_frame(size) do
    rows =
      for i <- 1..size do
        %{
          "id" => i,
          "name" => "row_#{i}",
          "value" => rem(i * 31, 1000),
          "active" => rem(i, 2) == 0
        }
      end

    %{"meta" => %{"count" => size, "kind" => "work_frame"}, "rows" => rows}
  end

  def echo(conn, params) do
    :telemetry.execute(@telemetry_event, %{count: 1}, %{from: :echo})

    # Round-trip the posted JSON body: decode happened in the Plug.Parsers
    # JSON parser, re-encode it here. Proves Jason decode + encode both ways.
    conn
    |> put_status(200)
    |> json(%{
      "ok" => true,
      "echo" => params,
      "telemetry_hits" => DreamAcceptance.FeatureMetrics.hits()
    })
  end
end
