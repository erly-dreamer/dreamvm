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

  @doc """
  Phase-0.5 mixed-workload endpoint: `GET /api/work?n=<n>&size=<k>`.

  Puts all four perf-relevant work classes on a single request path so the
  Phase-0.5 aggregate-application gate (ADR 0019) measures a realistic mix
  rather than one isolated kernel. The intent of the *cost balance* is that
  the JSON serialize + GC churn dominate; the compute kernel is a deliberate
  MINORITY -- just enough interpreted reduction-work to be on the path, not a
  hidden hot-loop. The four classes:

    * **COMPUTE (minority)** -- `compute_kernel/1`: a bounded recursive
      sum-of-squares-mod over `1..n`. Cheap; present so the request path
      exercises real interpreted reduction-work, not so it dominates.
    * **GC** -- builds and discards an `n`-element list of small maps, forcing
      minor-GC churn; reduced to a count so the build is not optimised away.
    * **SERIALIZE** -- `Jason.encode!` a nested map of ~`size` KB (a list of
      `size` rows of small maps): the large-payload JSON frame. We return the
      frame's `byte_size` + an `:erlang.phash2/1` digest rather than the giant
      body itself, so the *encode* is on the path but the response stays
      bounded and deterministic.
    * **ETS** -- `WorkTable.seed_and_bump(n, size)`: reset-then-update_counter
      a named public ETS table, returning `n + size`.

  ## Determinism (differential contract)

  The whole response body is a PURE FUNCTION of `n` and `size`: identical
  request -> identical bytes on both DREAM and C BEAM, independent of call
  order or how many times the endpoint was hit. That is why the ETS counter is
  per-request reset-and-bumped (a monotonic counter would differ by call
  order) and why the JSON frame is reduced to `byte_size` + `phash2` (stable
  hashes of stable content) rather than echoed. Bounds: `n` and `size` are
  clamped to `1..10_000` so a malformed/huge query cannot wedge the daemon.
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

  # Parse a query param to a positive integer clamped to 1..10_000; falls back
  # to `default` on a missing or non-integer value. Keeps the work bounded
  # (hard caps as correctness bounds) and deterministic across VMs.
  defp clamp_param(nil, default), do: default

  defp clamp_param(raw, default) when is_binary(raw) do
    case Integer.parse(raw) do
      {v, _rest} -> v |> max(1) |> min(10_000)
      :error -> default
    end
  end

  # COMPUTE (minority): bounded recursive sum of (i*i) rem 97 over 1..n.
  # Deterministic integer; cheap relative to the JSON/GC work.
  defp compute_kernel(n), do: compute_kernel(n, 0)
  defp compute_kernel(0, acc), do: acc
  defp compute_kernel(i, acc), do: compute_kernel(i - 1, acc + rem(i * i, 97))

  # GC: build an n-element list of small maps, then reduce to its length so the
  # allocation is not elided. The list is dropped on return -> minor-GC churn.
  defp gc_churn(n) do
    1..n
    |> Enum.map(fn i -> %{"i" => i, "sq" => i * i, "tag" => "row"} end)
    |> length()
  end

  # SERIALIZE source: a nested map whose `rows` list has `size` small maps.
  # ~size KB once Jason-encoded (each row encodes to ~tens of bytes).
  defp build_frame(size) do
    rows =
      for i <- 1..size do
        %{"id" => i, "name" => "row_#{i}", "value" => rem(i * 31, 1000), "active" => rem(i, 2) == 0}
      end

    %{"meta" => %{"count" => size, "kind" => "work_frame"}, "rows" => rows}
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
