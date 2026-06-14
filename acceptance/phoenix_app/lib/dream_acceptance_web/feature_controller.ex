defmodule DreamAcceptanceWeb.FeatureController do
  @moduledoc """
  A plain (non-LiveView) Plug/Phoenix controller that exercises a cluster of
  ordinary Phoenix/Elixir runtime features in one HTTP request, so the
  acceptance harness can differentially confirm them against C BEAM:

    * **Plug pipeline + Phoenix.Router** -- a plain `GET`/`POST` routed
      through `:api` (no LiveView state machine).
    * **JSON encoding (Jason / Phoenix `:json_library`)** -- the response
      body is `Jason`-encoded; round-trips a posted JSON body on `POST`.
    * **Telemetry** -- emits `[:dream_acceptance, :feature, :hit]` via
      `:telemetry.execute/3`; a handler attached at app boot
      (`DreamAcceptance.Application`) counts hits, and the running count is
      returned so the harness sees the handler fired.
    * **Task** -- a `Task.async/1` + `Task.await/1` round-trip computes part
      of the payload off the request process.
    * **DateTime / Calendar** -- `DateTime.utc_now/0` + `Calendar` formatting
      proves the time BIFs and the calendar pure code path.

  Everything here is DB-free and deterministic enough to assert on shape.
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

  @doc """
  Deliberate crash path: raises inside the controller action so Phoenix /
  Bandit must turn the process crash into a 500 response. Proves DREAM's
  error path (process exit -> Plug error rendering -> 500) matches C BEAM's
  shape rather than hanging or crashing the listener.
  """
  def boom(_conn, _params) do
    raise "deliberate acceptance crash"
  end

  def echo(conn, params) do
    :telemetry.execute(@telemetry_event, %{count: 1}, %{from: :echo})

    # Round-trip the posted JSON body: decode happened in the Plug.Parsers
    # JSON parser, re-encode it here. Proves Jason decode + encode both ways.
    conn
    |> put_status(200)
    |> json(%{"ok" => true, "echo" => params, "telemetry_hits" => DreamAcceptance.FeatureMetrics.hits()})
  end
end
