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

  **Element 7 -- the observability panel.** `dreamvm:native_info/0,1`,
  `dreamvm:resource_info/0` and `dreamvm:build_info/0` rendered live: the VM
  introspecting its own native tier IS a panel. It is not a mock dashboard over
  numbers this module keeps -- every value below is read out of the running VM
  at render time, and the panel shows the SAME native tier the rest of this page
  is built on: the `:pool_manager` gen_server of element 2 appears in
  `native_info`'s enumeration, and `ex_tokenize` (element 1) appears in its
  `nif_interceptions` list.

  The panel's law is HONESTY (`docs/rust-interop/08-observability.md`). Several
  of these fields answer a marked sentinel rather than a number the VM does not
  have:

    * `rust_memory => unknown` -- there is no per-process system-heap
      attribution.
    * `resources => []` -- resource ownership is not attributed per-process
      (the node-wide counts are `resource_info/0`'s).
    * `pool_size => unknown` -- DREAM offloads onto tokio's default blocking
      pool, which it neither configures nor counts.
    * `generated => false` + `undefined` hashes -- this daemon is a plain
      `cargo build` of `dreamvm`, not a `dreamvm build` output, so there is
      genuinely no manifest provenance to report.

  Rendering any of those as `0`, or as an empty cell (which reads as zero), is
  the exact lie 08 exists to forbid, so [`honest/1`](`honest/1`) renders a
  sentinel AS ITSELF and the acceptance test asserts that it did.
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

    # Element 8: the SAME call shape, against a process on the FIBER tier -- a
    # Rust coroutine, not a Rust gen_server. This line is deliberately
    # indistinguishable from the one above it, because that is the whole claim.
    {:stats, docs_seen, bytes_seen, sweeps, watch_incarnation} =
      GenServer.call(:doc_watcher, :stats)

    {:ok,
     socket
     |> assign(
       version: ExTokenize.version(),
       watch_docs: docs_seen,
       watch_bytes: bytes_seen,
       watch_sweeps: sweeps,
       watch_incarnation: watch_incarnation,
       tokens: [],
       in_flight: 0,
       job_state: "idle",
       distinct: 0,
       last_result: "none",
       pool_in_use: in_use,
       pool_capacity: capacity,
       pool_incarnation: incarnation,
       # Element 7: the panel is populated on the DEAD render too, so a plain
       # `GET /tokenboard` already carries the VM's own account of its native
       # tier -- no WebSocket, no JS.
       panel: native_panel()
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

  # ==================================================================
  # ELEMENT 8 -- the fiber tier
  # ==================================================================

  # Read the doc watcher's counters, and optionally hand it a document first.
  #
  # `sweeps` is the load-bearing field. It is bumped by the fiber's own receive
  # TIMEOUT, so it climbs only while the scheduler keeps resuming the coroutine
  # over wall-clock time. A watcher that answered `:stats` but never swept would
  # be a coroutine that runs exactly when poked and is dead in between -- and,
  # historically, a boot-spawned fiber was worse than that: it pinned to the boot
  # thread and was then resumed from the run-loop thread, which is why element 8
  # was held back for a milestone. A climbing sweep count is that fix, observed
  # from Elixir.
  @impl true
  def handle_event("watch_stats", params, socket) do
    # `phx-value-*` attributes arrive as STRINGS from a real browser, so the
    # cast is here rather than in the caller -- same shape as `start_job`'s "mb".
    if bytes = params["note"] do
      {:noted, _seen} = GenServer.call(:doc_watcher, {:note, String.to_integer(bytes)})
    end

    {:stats, docs, bytes_seen, sweeps, incarnation} = GenServer.call(:doc_watcher, :stats)

    {:reply,
     %{
       "docs" => docs,
       "bytes" => bytes_seen,
       "sweeps" => sweeps,
       "incarnation" => incarnation,
       "pid" => watcher_pid()
     },
     assign(socket,
       watch_docs: docs,
       watch_bytes: bytes_seen,
       watch_sweeps: sweeps,
       watch_incarnation: incarnation
     )}
  end

  defp watcher_pid do
    case Process.whereis(:doc_watcher) do
      nil -> "none"
      pid -> inspect(pid)
    end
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

  # ==================================================================
  # ELEMENT 6: typed imports -- the native hot path calls LIVE Elixir policy.
  # ==================================================================

  # `ExTokenize.score/1` tokenizes natively and then calls
  # `DreamAcceptance.Rules.weight/1` once per token through an
  # `#[import(inline)]`: the Elixir callee runs on the caller's own process and
  # reductions, with no process hop. The scoring RULE is policy and lives in
  # Elixir (reloadable on a running node); the loop that applies it thousands of
  # times is Rust. A stock-BEAM NIF cannot call back into Elixir at all.
  @impl true
  def handle_event("score", _params, socket) do
    {:reply, %{"score" => ExTokenize.score(@sample)}, socket}
  end

  # The R6 fault contract, fired rather than described. The imported Elixir body
  # SUSPENDS (blocks in a receive), and an inline callee runs on the caller's own
  # stack with nowhere to park -- so the VM must raise the catchable, NAMED
  # `inline_apply_suspended` rather than deadlocking a scheduler or killing the
  # caller with an opaque reason.
  @impl true
  def handle_event("score_suspending", _params, socket) do
    case ExTokenize.score_suspending("parseHTTPResponse") do
      {:error, :inline_apply_suspended} -> {:reply, %{"faulted" => true}, socket}
      {:ok, w} -> {:reply, %{"faulted" => false, "weight" => w}, socket}
    end
  end

  # ==================================================================
  # ELEMENT 4(b): the in-scheduler specialist -- a native gen_call over the
  # NATIVE AWAIT seam.
  # ==================================================================

  # `ExTokenize.config_fetch/2` is a native BIF that runs ON the scheduler
  # thread. It sends OTP's local-infinity `$gen_call` envelope to
  # `:config_server` -- an ORDINARY Elixir GenServer, which has no idea its
  # caller is Rust -- and then parks THIS process on its mailbox watching the
  # correlation ref, with a deadline. The VM resumes us with the matched reply
  # (`{:ok, {ref, value}}`) or `:timeout`.
  #
  # Two things are deliberately visible rather than hidden:
  #
  #   * The correlation ref comes back in the tuple. A native await resolves into
  #     the CALLER's return value -- there is no hook that re-enters the Rust body
  #     with the reply -- so the native cannot strip the wire tag. It also cannot
  #     demonitor, which is why we do that here. Both are the same root gap, and
  #     the demo states it rather than papering over it with an Elixir wrapper
  #     that pretends the shape is prettier than it is.
  #
  #   * `"black_hole"` is a key the config server accepts and never answers, so
  #     the DEADLINE arm of the seam is exercised by an honest never-reply rather
  #     than by killing the server (which would prove the monitor's DOWN instead).
  @impl true
  def handle_event("config_fetch", %{"key" => key, "ms" => ms}, socket) do
    {:reply, await_config(key, String.to_integer(ms)), socket}
  end

  # The same call, made from a JOB PROCESS rather than from this LiveView's own
  # process -- which is what the tokenizer path would do anyway (a per-request
  # worker asks for the config, the dashboard renders the answer).
  #
  # It is also, today, the only shape in which the seam's DEADLINE arm is sound:
  # a timed-out await resumed inside a `proc_lib` gen_server process raises
  # `badarg` instead of resolving `:timeout` (see the module note below and the
  # acceptance test). Keeping BOTH events is deliberate -- the broken one is what
  # the ignored regression test drives, and deleting it would hide the defect.
  @impl true
  def handle_event("config_fetch_job", %{"key" => key, "ms" => ms}, socket) do
    parent = self()
    delay = String.to_integer(ms)

    spawn(fn -> send(parent, {:config_reply, await_config(key, delay)}) end)

    reply =
      receive do
        {:config_reply, r} -> r
      after
        10_000 -> %{"stalled" => true}
      end

    {:reply, reply, socket}
  end

  # The native await, and what its two resolutions mean.
  #
  # `{:ok, {ref, value}}` -- the config server answered. The correlation ref is
  # ALSO the monitor ref (OTP's local-infinity `gen:do_call/4` uses one for both),
  # and a native await has no resume hook to demonitor from, so the caller owns
  # the cleanup. `:timeout` -- the deadline elapsed.
  defp await_config(key, delay_ms) do
    case ExTokenize.config_fetch(key, delay_ms) do
      {:ok, {ref, value}} when is_reference(ref) ->
        Process.demonitor(ref, [:flush])
        %{"value" => value, "awaited" => true}

      :timeout ->
        %{"timed_out" => true}
    end
  end

  # ==================================================================
  # ELEMENT 5: timers both ways -- one wheel underneath.
  # ==================================================================

  # Arm a reap timer FROM RUST. `ExTokenize.arm_reap/2` is a native body holding
  # an `Env`; it calls the VM's own `send_after` verb, so `:reap` reaches the
  # (also Rust) pool manager's mailbox off the ordinary BEAM timer wheel. Nothing
  # on this page owns a timer, and no Rust thread is sleeping anywhere.
  #
  # The manager reclaims the leaked slot when it fires, and arms its OWN
  # receive-timeout on the way out -- `{noreply, State, Timeout}` in the
  # erly-core, the other direction of the same element. Both are observable
  # through `:timers` below, and each counter only moves when a timer FIRES.
  @impl true
  def handle_event("arm_reap", %{"ms" => ms}, socket) do
    delay = String.to_integer(ms)
    ref = ExTokenize.arm_reap(:pool_manager, delay)

    {:reply, %{"armed" => is_reference(ref), "ms" => delay}, socket}
  end

  # Read the timer counters. `reaped` moved only if the Rust-armed `send_after`
  # actually delivered; `idle_timeouts` moved only if the erly-core
  # receive-timeout actually fired.
  @impl true
  def handle_event("pool_timers", _params, socket) do
    {:timers, reaped, idle_timeouts} = GenServer.call(:pool_manager, :timers)

    {:reply, %{"reaped" => reaped, "idle_timeouts" => idle_timeouts}, socket}
  end

  # The VM introspecting its own native tier. `in_flight` is a REAL count of
  # processes parked on an in-flight blocking trap, not a gauge we maintain.
  @impl true
  def handle_event("poll_pool", _params, socket) do
    info = :dreamvm.blocking_pool_info()
    in_flight = Map.get(info, :in_flight, -1)

    {:reply, %{"in_flight" => in_flight}, assign(socket, in_flight: in_flight)}
  end

  # ==================================================================
  # ELEMENT 7: the observability panel.
  # ==================================================================

  # Re-read the VM's native tier. Every click re-runs the BIFs, so the panel is
  # LIVE state and not a boot-time snapshot -- which is what the acceptance test
  # proves by killing `:pool_manager` and watching the enumeration follow the
  # supervisor's replacement pid.
  @impl true
  def handle_event("native_panel", _params, socket) do
    panel = native_panel()
    {:reply, panel, assign(socket, panel: panel)}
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

    <h2>fiber tier (element 8, experimental)</h2>
    <div id="tb-watch-docs">{@watch_docs}</div>
    <div id="tb-watch-bytes">{@watch_bytes}</div>
    <div id="tb-watch-sweeps">{@watch_sweeps}</div>
    <div id="tb-watch-incarnation">{@watch_incarnation}</div>

    <h2>native tier</h2>
    <div id="tb-native-count">{length(@panel["natives"])}</div>
    <div id="tb-native-types">{Enum.map_join(@panel["natives"], ",", & &1["type"])}</div>
    <div id="tb-native-pids">{Enum.map_join(@panel["natives"], ",", & &1["pid"])}</div>
    <div id="tb-native-home">{@panel["lens"]["home"]}</div>
    <div id="tb-native-crate">{@panel["lens"]["crate"]["name"]}</div>
    <div id="tb-native-crate-version">{@panel["lens"]["crate"]["version"]}</div>
    <div id="tb-native-pending">{@panel["lens"]["pending"]}</div>
    <div id="tb-nif-interceptions">{Enum.join(@panel["lens"]["nif_interceptions"], ",")}</div>
    <div id="tb-dangling-imports">{@panel["lens"]["dangling_imports"]}</div>
    <div id="tb-ex-tokenize-loaded">{to_string(@panel["ex_tokenize_loaded"])}</div>

    <h2>honest sentinels -- the VM does not know these, and says so</h2>
    <div id="tb-rust-memory">{@panel["lens"]["rust_memory"]}</div>
    <div id="tb-native-resources">{@panel["lens"]["resources"]}</div>
    <div id="tb-pool-size">{@panel["pool_size"]}</div>
    <div id="tb-build-generated">{to_string(@panel["build"]["generated"])}</div>
    <div id="tb-build-manifest">{@panel["build"]["manifest_sha256"]}</div>

    <h2>resource types</h2>
    <div id="tb-resource-types">
      {Enum.map_join(@panel["resources"], ",", &"#{&1["type"]}=#{&1["live"]}")}
    </div>

    <button id="tokenize" phx-click="tokenize_sample">tokenize</button>
    <button id="start-job" phx-click="start_job" phx-value-mb="48">start job</button>
    <button id="cancel-job" phx-click="cancel_job">cancel job</button>
    <button id="poll-pool" phx-click="poll_pool">poll pool</button>
    <button id="pool-stats" phx-click="pool_stats">pool stats</button>
    <button id="pool-reserve" phx-click="pool_reserve">reserve</button>
    <button id="pool-kill" phx-click="pool_kill">kill pool</button>
    <button id="pool-pid" phx-click="pool_pid">pool pid</button>
    <button id="native-panel" phx-click="native_panel">refresh native panel</button>
    """
  end

  # ==================================================================
  # ELEMENT 7: reading the VM's own account of its native tier.
  # ==================================================================

  # The whole panel, read fresh out of the running VM.
  #
  # Four `dreamvm:*` verbs, each answering a question no BEAM verb can:
  #
  #   * `native_info/0` -- WHICH pids are native, and what tier each is. Note it
  #     is a PAGED enumeration (`{Page, Continuation}`, the `ets:select/1`
  #     idiom); the demo's native tier fits in one page, and the panel says so
  #     rather than pretending the verb is unpaged.
  #   * `native_info(Pid)` -- the per-process lens: home, crate, pending state,
  #     and the node-wide native-health aggregates (dangling imports, observed
  #     NIF interceptions).
  #   * `resource_info/0` -- live instance counts per registered NIF resource
  #     type, node-wide.
  #   * `build_info/0` -- what native crates this binary was assembled from.
  #
  # ...plus `blocking_pool_info/0`, which element 3 already leans on.
  defp native_panel do
    {natives, cont} = :dreamvm.native_info()
    pool = Process.whereis(:pool_manager)
    lens = if pool, do: :dreamvm.native_info(pool), else: :undefined
    build = :dreamvm.build_info()
    pool_info = :dreamvm.blocking_pool_info()

    %{
      "natives" =>
        Enum.map(natives, fn {pid, type} ->
          %{"pid" => inspect(pid), "type" => Atom.to_string(type)}
        end),
      # `$end_of_natives` means the whole native tier fit in this page.
      "page_complete" => cont == :"$end_of_natives",
      "pool_pid" => pool_pid(),
      # `native_info/1` on the LiveView's OWN pid. It must answer `undefined`:
      # this process is ordinary BEAM, and a lens that answered anything else
      # would be enumerating processes rather than identifying native ones.
      "self_is_native" => :dreamvm.native_info(self()) != :undefined,
      "lens" => lens_panel(lens),
      "resources" =>
        Enum.map(:dreamvm.resource_info(), fn {type, live} ->
          %{"type" => Atom.to_string(type), "live" => live}
        end),
      "build" => %{
        "generated" => Map.fetch!(build, :generated),
        "manifest_sha256" => honest(Map.fetch!(build, :manifest_sha256)),
        "lockfile_sha256" => honest(Map.fetch!(build, :lockfile_sha256)),
        "natives" => Enum.map(Map.fetch!(build, :natives), &honest_native_crate/1)
      },
      "in_flight" => Map.fetch!(pool_info, :in_flight),
      "pool_size" => honest(Map.fetch!(pool_info, :pool_size)),
      # Element 1's wrapper module, as the VM sees it. `DreamAcceptance.Application`
      # loads it at boot precisely so its `@on_load` -- and therefore the
      # `load_nif/2` fake-ok -- actually runs; this cell is where the panel says
      # whether that happened, and it is what makes `nif_interceptions` non-empty.
      "ex_tokenize_loaded" => :erlang.module_loaded(ExTokenize)
    }
  end

  # The per-pid lens, with every sentinel field kept as the sentinel it is.
  defp lens_panel(:undefined), do: %{"present" => false}

  defp lens_panel(lens) do
    %{
      "present" => true,
      "type" => honest(Map.fetch!(lens, :type)),
      "home" => honest(Map.fetch!(lens, :home)),
      "crate" => honest_crate(Map.fetch!(lens, :crate)),
      # THE sentinel. `unknown` is not `0`, and the panel must not round it to
      # one: DREAM does not attribute system-heap bytes per process, and saying
      # "0 bytes of Rust memory" would be a fabrication with a plausible face.
      "rust_memory" => honest(Map.fetch!(lens, :rust_memory)),
      "pending" => honest(Map.fetch!(lens, :pending)),
      # Also a sentinel, and a subtler one: `[]` here does NOT mean "holds no
      # resources", it means "resource ownership is not attributed per-process".
      # Rendering it as a count of zero would invent an attribution the VM does
      # not perform, so it is labelled rather than counted.
      "resources" => honest_resources(Map.fetch!(lens, :resources)),
      "dangling_imports" => length(Map.fetch!(lens, :dangling_imports)),
      # The panel's tie back to element 1: `ex_tokenize`'s `load_nif` was
      # intercepted at load, and the VM remembers that it was.
      "nif_interceptions" => Enum.map(Map.fetch!(lens, :nif_interceptions), &to_string/1)
    }
  end

  # `crate => #{name => B, version => B}` for a known tier, or the atom
  # `unknown` for a native type the VM does not recognise -- which the panel
  # shows as `unknown` rather than guessing a crate name.
  defp honest_crate(%{name: name, version: version}), do: %{"name" => name, "version" => version}
  defp honest_crate(:unknown), do: %{"name" => "unknown", "version" => "unknown"}

  defp honest_native_crate(%{name: name, source: source}),
    do: %{"name" => to_string(name), "source" => to_string(source)}

  # The honesty rule, in one function.
  #
  # A `dreamvm:*` introspection value is either a real number the VM tracks or a
  # marked sentinel atom (`unknown` / `undefined`) standing in for a number it
  # does NOT track. `honest/1` renders the sentinel as its own name, so the panel
  # can never quietly show a plausible-looking figure where the VM has no answer.
  # That is the design law of `08-observability.md`, and it is what the
  # acceptance test asserts on the rendered page.
  defp honest(v) when is_integer(v), do: Integer.to_string(v)
  defp honest(v) when is_binary(v), do: v
  defp honest(v) when is_atom(v), do: Atom.to_string(v)

  # `resources => []` is a "not measured" sentinel, not a zero. Say so.
  defp honest_resources([]), do: "[] (not attributed per-process)"
  defp honest_resources(list), do: Enum.map_join(list, ",", &to_string/1)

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
