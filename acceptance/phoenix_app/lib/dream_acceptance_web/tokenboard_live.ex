defmodule DreamAcceptanceWeb.TokenboardLive do
  @moduledoc """
  Tokenboard -- the v0.8 acceptance demo's front (`docs/rust-interop/09-acceptance.md`).

  A dashboard over a document-tokenizing pipeline whose tokenizer is the
  `ex_tokenize` ported NIF package. Throwaway-quality by design: the artifact is
  the passing test (`crates/dreamvm-acceptance/tests/tokenboard_seams.rs`), not a
  product.

  ## The seams this page makes load-bearing

  **Element 1 -- the ported NIF package.** Every token on this page comes from
  `ExTokenize`, whose Elixir source is byte-identical to what would run on stock
  BEAM (`@on_load` + `:erlang.nif_error/1` stubs) and whose Rust half is
  compiled into the VM. `@sample` deliberately contains a camelCase identifier,
  because that is the token the 1.2 -> 1.3 crate roll changes its mind about.

  **Element 3 -- dirty-CPU offload + cancellation.** "Start job" spawns a
  process that tokenizes a multi-megabyte document. `ExTokenize.term_frequency/1`
  is a dirty-CPU native, so that work lands on the blocking pool rather than a
  scheduler thread.

  Two things follow, and the acceptance test asserts both:

    * **This page stays responsive while the job runs.** Polling the pool
      mid-job round-trips over the same LiveView socket the job was started
      from. If the tokenizer ran on the scheduler, that click would stall behind
      it. Responsiveness under load is not decoration here -- it IS the proof
      that the offload happened.
    * **Cancelling frees the pool thread.** "Cancel job" kills the worker.
      DREAM drops the trap future, which drops the cancel guard, which flips the
      worker's token; the tokenizer notices at its next 64 KiB chunk boundary
      and bails. `dreamvm:blocking_pool_info/0` reports the real in-flight count
      falling back to zero.

  Cancellation is COOPERATIVE, and the demo says so rather than implying magic:
  the native body polls a token at chunk boundaries. A native that never polled
  would run to completion no matter who killed it.

  **Element 2 -- a Rust gen_server supervised from the Elixir tree.**
  `:pool_manager` is written in Rust. Every call to it on this page is a plain
  `GenServer.call/2`, and nothing in this module knows or could tell that the
  process on the other end is not an Elixir `GenServer` -- which is the design
  law the element exists to prove.

  It is an ADMISSION GATE, not a readout: `start_job` must get a `{:reserved,
  _}` from the Rust service before it spawns a tokenizer, and the service
  answers `:at_capacity` once its capacity (supplied by the Elixir child spec,
  see `DreamAcceptance.Application`) is taken. Delete the Rust service and this
  page stops being able to start jobs at all. A panel that merely displayed
  Rust-supplied numbers would be decoration; a gate that decides whether Elixir
  code runs is a seam.

  "Kill pool" kills the native process so the acceptance test can watch the
  Elixir supervisor stand a fresh one back up. The proof that the restart is
  real -- rather than a re-registration of the same process -- is the
  incarnation counter in `:stats`, which the Rust service bumps in its `init`.
  """

  use Phoenix.LiveView

  # Deliberately contains `parseHTTPResponse`: under the 1.2 rule that is ONE
  # token. The 1.3 roll splits camelCase, so this line is where the mixed-version
  # window becomes visible on screen instead of in a log.
  @sample "the quick brown fox parseHTTPResponse jumps over the lazy dog"

  # One repetition of the filler line. `:binary.copy/2` builds the big document
  # at C speed, so generating it is not what the demo is timing.
  @filler "the quick brown fox jumps over the lazy dog parseHTTPResponse "

  @impl true
  def mount(_params, _session, socket) do
    # The dead render already calls the Rust gen_server: `:stats` on mount means a
    # `GET /tokenboard` that returns 200 has ALREADY round-tripped through the
    # native service under the Elixir supervisor. If the child spec had not
    # started it, this is where the page would die.
    {:stats, in_use, capacity, _admitted, incarnation} = GenServer.call(:pool_manager, :stats)

    {:ok,
     socket
     |> assign(
       version: ExTokenize.version(),
       tokens: [],
       in_flight: 0,
       job_state: "idle",
       distinct: 0,
       last_result: "none",
       pool_in_use: in_use,
       pool_capacity: capacity,
       pool_incarnation: incarnation
     )}
  end

  # Element 1: tokenize a small document through the NIF wrapper. The rendered
  # token list is what the 1.2 -> 1.3 roll visibly changes.
  #
  # The handlers below reply with an explicit map as well as assigning, so the
  # acceptance test can assert on named JSON keys in the `phx_reply` instead of
  # reverse-engineering which positional slot of the rendered diff a value
  # landed in. The page still renders every value -- the reply is for the test's
  # benefit, the render is for the demo's.
  @impl true
  def handle_event("tokenize_sample", _params, socket) do
    tokens = ExTokenize.tokenize(@sample)

    {:reply, %{"tokens" => tokens, "version" => socket.assigns.version},
     assign(socket, tokens: tokens)}
  end

  # Element 3: start a large tokenization job in a separate process.
  #
  # ...but ONLY if the Rust pool manager admits it (element 2). This is a plain
  # `GenServer.call/2` to a registered name; the fact that `:pool_manager` is a
  # Rust process is invisible here, and the reply is what decides whether any
  # Elixir code runs next. A refusal is not an error -- the manager is telling us
  # its capacity is taken, and the honest thing is to not start the job.
  #
  # The work runs in a spawned worker, not in this LiveView, for the same reason
  # it would on stock BEAM: a LiveView that blocks is a LiveView that stops
  # rendering. The worker is what the demo kills.
  @impl true
  def handle_event("start_job", %{"mb" => mb}, socket) do
    bytes = String.to_integer(mb) * 1024 * 1024

    case GenServer.call(:pool_manager, {:reserve, bytes}) do
      :at_capacity ->
        {:reply, %{"started" => false, "reason" => "at_capacity"},
         assign(socket, job_state: "refused")}

      {:reserved, in_use} ->
        reps = div(bytes, byte_size(@filler))
        parent = self()

        {pid, _ref} =
          spawn_monitor(fn ->
            doc = :binary.copy(@filler, reps)
            # The dirty-CPU native. This process parks on a trap while the
            # blocking pool tokenizes; killing it here is what arms the cancel
            # token.
            freq = ExTokenize.term_frequency(doc)
            send(parent, {:job_done, result_tag(freq), distinct_count(freq)})
          end)

        {:reply, %{"started" => true, "in_use" => in_use},
         assign(socket, job_pid: pid, job_state: "running")}
    end
  end

  # Kill the worker mid-offload. The pool thread is freed cooperatively: the
  # native notices its token at the next chunk boundary.
  #
  # The admission slot goes back to the Rust manager on the way out -- an
  # ordinary `GenServer.call/2` again.
  @impl true
  def handle_event("cancel_job", _params, socket) do
    case socket.assigns[:job_pid] do
      nil ->
        {:reply, %{"cancelled" => false}, socket}

      pid ->
        Process.exit(pid, :kill)
        {:released, _in_use} = GenServer.call(:pool_manager, :release)
        {:reply, %{"cancelled" => true}, assign(socket, job_state: "cancelled")}
    end
  end

  # ==================================================================
  # ELEMENT 2: the Rust gen_server, called exactly like an Elixir one.
  # ==================================================================

  # Read the manager's counters. The tuple match is itself an assertion: a Rust
  # service replying with any other shape would raise MatchError right here.
  #
  # `incarnation` is bumped inside the Rust `init`, so it is the witness that a
  # restart really re-ran `init` rather than the name simply resolving again.
  @impl true
  def handle_event("pool_stats", _params, socket) do
    {:stats, in_use, capacity, admitted, incarnation} = GenServer.call(:pool_manager, :stats)

    {:reply,
     %{
       "in_use" => in_use,
       "capacity" => capacity,
       "admitted" => admitted,
       "incarnation" => incarnation,
       "pid" => pool_pid()
     }, assign(socket, pool_capacity: capacity, pool_incarnation: incarnation)}
  end

  # Take an admission slot without starting a job -- how the test drives the
  # manager to its capacity and watches it refuse.
  @impl true
  def handle_event("pool_reserve", _params, socket) do
    case GenServer.call(:pool_manager, {:reserve, 1}) do
      {:reserved, in_use} -> {:reply, %{"admitted" => true, "in_use" => in_use}, socket}
      :at_capacity -> {:reply, %{"admitted" => false}, socket}
    end
  end

  # Kill the Rust process. The Elixir supervisor is linked to it (spawn_native is
  # start_link-shaped), so this is the beat that proves the supervision is real:
  # the tree must stand a fresh native service back up, unprompted.
  @impl true
  def handle_event("pool_kill", _params, socket) do
    case Process.whereis(:pool_manager) do
      nil ->
        {:reply, %{"killed" => false}, socket}

      pid ->
        Process.exit(pid, :kill)
        {:reply, %{"killed" => true, "was" => inspect(pid)}, socket}
    end
  end

  # Who is registered as :pool_manager right now? The test polls this after the
  # kill: a DIFFERENT pid means the supervisor restarted the child.
  @impl true
  def handle_event("pool_pid", _params, socket) do
    {:reply, %{"pid" => pool_pid()}, socket}
  end

  # The VM introspecting its own native tier. `in_flight` is a REAL count of
  # processes parked on an in-flight blocking trap, not a gauge we maintain.
  @impl true
  def handle_event("poll_pool", _params, socket) do
    info = :dreamvm.blocking_pool_info()
    in_flight = Map.get(info, :in_flight, -1)

    {:reply, %{"in_flight" => in_flight}, assign(socket, in_flight: in_flight)}
  end

  # Did the job finish on its own, or did we kill it mid-flight? The acceptance
  # test needs to tell those apart: a cancellation proof that silently passes
  # because the job had already completed would be proving nothing.
  #
  # `distinct` is only ever set by the `:job_done` message, which a killed
  # worker never sends. So `distinct == 0` after a cancel is the evidence that
  # the tokenization really was interrupted.
  @impl true
  def handle_event("job_status", _params, socket) do
    {:reply,
     %{
       "job_state" => socket.assigns.job_state,
       "distinct" => socket.assigns.distinct,
       "last_result" => socket.assigns.last_result,
       "cancelled_jobs" => ExTokenize.cancelled_jobs()
     }, socket}
  end

  # `last_result` is the SHAPE the native handed back:
  #
  #   * "map"       -- it tokenized the whole document.
  #   * "other"     -- the caller was KILLED while parked on the trap, so it
  #                    resumed with the interrupt's own `{:error, :closed}` and
  #                    never saw what the native returned.
  #
  # Which is why the cancellation proof reads `ExTokenize.cancelled_jobs/0`
  # instead: the counter is bumped INSIDE the native body when it observes its
  # token, so it survives the caller being killed.
  @impl true
  def handle_info({:job_done, tag, distinct}, socket) do
    # A job that finished on its own hands its admission slot back. (A KILLED
    # worker never sends this, which is why `cancel_job` releases explicitly.)
    {:released, _in_use} = GenServer.call(:pool_manager, :release)
    {:noreply, assign(socket, job_state: "done", distinct: distinct, last_result: tag)}
  end

  # A cancelled worker's DOWN. Expected -- cancellation is how the demo ends the
  # job, so this is not an error path.
  @impl true
  def handle_info({:DOWN, _ref, :process, _pid, _reason}, socket) do
    {:noreply, socket}
  end

  @impl true
  def render(assigns) do
    ~H"""
    <div id="tb-version">{@version}</div>
    <div id="tb-tokens">{Enum.join(@tokens, "|")}</div>
    <div id="tb-inflight">{@in_flight}</div>
    <div id="tb-job">{@job_state}</div>
    <div id="tb-distinct">{@distinct}</div>

    <div id="tb-pool-capacity">{@pool_capacity}</div>
    <div id="tb-pool-incarnation">{@pool_incarnation}</div>

    <button id="tokenize" phx-click="tokenize_sample">tokenize</button>
    <button id="start-job" phx-click="start_job" phx-value-mb="48">start job</button>
    <button id="cancel-job" phx-click="cancel_job">cancel job</button>
    <button id="poll-pool" phx-click="poll_pool">poll pool</button>
    <button id="pool-stats" phx-click="pool_stats">pool stats</button>
    <button id="pool-reserve" phx-click="pool_reserve">reserve</button>
    <button id="pool-kill" phx-click="pool_kill">kill pool</button>
    <button id="pool-pid" phx-click="pool_pid">pool pid</button>
    """
  end

  # The registered native process, as a string the wire can carry. `nil` while a
  # restart is in flight, which is a real state the test has to be able to see.
  defp pool_pid do
    case Process.whereis(:pool_manager) do
      nil -> "none"
      pid -> inspect(pid)
    end
  end

  # A cancelled `term_frequency/1` returns the atom `:cancelled` rather than a
  # map -- the caller is being killed and the value goes nowhere, but the demo
  # should not pretend it got a result.
  defp distinct_count(freq) when is_map(freq), do: map_size(freq)
  defp distinct_count(_), do: 0

  # `:cancelled` is the atom ex_tokenize's native body returns when it notices
  # its cancel token at a chunk boundary. Nothing else produces it, which is
  # what makes it usable as proof.
  defp result_tag(freq) when is_map(freq), do: "map"
  defp result_tag(:cancelled), do: "cancelled"
  defp result_tag(_), do: "other"
end
