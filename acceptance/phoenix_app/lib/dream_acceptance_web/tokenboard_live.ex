defmodule DreamAcceptanceWeb.TokenboardLive do
  @moduledoc """
  LiveView interface for the Tokenboard Rust interop example.

  The page drives a document tokenizer implemented in Rust and exposes the
  runtime state used by the acceptance tests. It demonstrates several ways
  Elixir and Rust code can cooperate:

    * `ExTokenize` uses an ordinary NIF-shaped Elixir wrapper whose bodies are
      linked into the DREAM executable.
    * `:pool_manager` is a Rust gen server supervised by the Elixir application
      and called with `GenServer.call/2`.
    * large tokenization jobs run on the blocking pool and observe cooperative
      cancellation.
    * `:doc_watcher` is a supervised Rust fiber that receives the same ordinary
      gen-server calls.
    * native code calls the live `DreamAcceptance.Rules` Elixir policy through
      typed imports.
    * the page renders native process, resource, blocking-pool, code-loading,
      and assembly information reported by the running VM.

  Cancellation is cooperative: the tokenizer checks its cancellation token at
  64 KiB chunk boundaries. Killing a caller cannot stop native work that never
  checks its token.
  """

  use Phoenix.LiveView

  # `parseHTTPResponse` stays one token under the whitespace-only rule.
  @sample "the quick brown fox parseHTTPResponse jumps over the lazy dog"

  # `:binary.copy/2` builds large inputs without an Elixir concatenation loop.
  @filler "the quick brown fox jumps over the lazy dog parseHTTPResponse "

  @impl true
  def mount(_params, _session, socket) do
    # The dead render already calls the Rust gen_server: `:stats` on mount means a
    # `GET /tokenboard` that returns 200 has ALREADY round-tripped through the
    # native service under the Elixir supervisor. If the child spec had not
    # started it, this is where the page would die.
    {:stats, in_use, capacity, _admitted, incarnation} = GenServer.call(:pool_manager, :stats)

    # The fiber supports the same call shape as the native gen server above.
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
       # Populate the panel during the disconnected render as well as LiveView
       # updates, so a plain GET exposes the same runtime information.
       panel: native_panel()
     )}
  end

  # Tokenize a small document through the NIF wrapper.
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

  # Start a large tokenization job only if the Rust pool manager admits it.
  # This is a plain
  # `GenServer.call/2` to a registered name; the fact that `:pool_manager` is a
  # Rust process is invisible here, and the reply is what decides whether any
  # Elixir code runs next. A refusal is not an error -- the manager is telling us
  # its capacity is taken, so no job is started.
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
        # Build the input before starting the worker. The acceptance client gets
        # its reply only after the document exists, so its first pool sample
        # races the native offload rather than an unrelated binary allocation.
        doc = :binary.copy(@filler, reps)

        {pid, _ref} =
          spawn_monitor(fn ->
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

  # The Rust gen server, called like an Elixir gen server.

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

  # The native fiber.

  # Read the doc watcher's counters, and optionally hand it a document first.
  #
  # `sweeps` is bumped by the fiber's receive timeout, so it climbs only while
  # the scheduler keeps resuming the coroutine over wall-clock time.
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
  # start_link-shaped), so the tree must start a fresh native service.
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
  # kill: a different pid means the supervisor restarted the child.
  @impl true
  def handle_event("pool_pid", _params, socket) do
    {:reply, %{"pid" => pool_pid()}, socket}
  end

  # Typed imports: the native hot path calls live Elixir policy.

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

  # The imported Elixir body blocks in a receive. An inline callee runs on the
  # caller's own stack with nowhere to park, so the VM raises the catchable
  # `inline_apply_suspended` rather than deadlocking a scheduler or killing the
  # caller with an opaque reason.
  @impl true
  def handle_event("score_suspending", _params, socket) do
    case ExTokenize.score_suspending("parseHTTPResponse") do
      {:error, :inline_apply_suspended} -> {:reply, %{"faulted" => true}, socket}
      {:ok, w} -> {:reply, %{"faulted" => false, "weight" => w}, socket}
    end
  end

  # A scheduler-bound native gen-server call using mailbox await.

  # `ExTokenize.config_fetch/2` is a native BIF that runs on the scheduler
  # thread. It sends OTP's local-infinity `$gen_call` envelope to
  # `:config_server`, an ordinary Elixir GenServer, and then parks this process
  # on its mailbox watching the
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
  #     the deadline is exercised by a request that never receives a reply rather
  #     than by killing the server (which would prove the monitor's DOWN instead).
  @impl true
  def handle_event("config_fetch", %{"key" => key, "ms" => ms}, socket) do
    {:reply, await_config(key, String.to_integer(ms)), socket}
  end

  # Make the same call from a job process. Keeping both events exercises the
  # await from two ordinary caller shapes: a long-lived gen_server and a
  # short-lived worker.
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

  # Timers armed from both sides of the boundary.

  # Arm a reap timer from Rust. `ExTokenize.arm_reap/2` is a native body holding
  # an `Env`; it calls the VM's own `send_after` verb, so `:reap` reaches the
  # (also Rust) pool manager's mailbox off the ordinary BEAM timer wheel. Nothing
  # on this page owns a timer, and no Rust thread is sleeping anywhere.
  #
  # The manager reclaims the leaked slot when it fires, and arms its OWN
  # receive-timeout on the way out -- `{noreply, State, Timeout}` in the
  # erly-core. Both timer paths are observable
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

  # Runtime observability panel.

  # Re-read the VM's native tier. Every click re-runs the BIFs, so the panel is
  # LIVE state and not a boot-time snapshot -- which is what the acceptance test
  # proves by killing `:pool_manager` and watching the enumeration follow the
  # supervisor's replacement pid.
  @impl true
  def handle_event("native_panel", _params, socket) do
    panel = native_panel()
    {:reply, panel, assign(socket, panel: panel)}
  end

  # Distinguish a completed job from one killed while native work was active.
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
  # The test therefore also reads `ExTokenize.cancelled_jobs/0`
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

    <h2>native fiber (experimental)</h2>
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

    <h2>runtime measurements and unavailable values</h2>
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

  # Read the VM's native process and resource information.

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
  # The panel also uses `blocking_pool_info/0`.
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
        "manifest_sha256" => display_value(Map.fetch!(build, :manifest_sha256)),
        "lockfile_sha256" => display_value(Map.fetch!(build, :lockfile_sha256)),
        "natives" => Enum.map(Map.fetch!(build, :natives), &native_crate_panel/1)
      },
      "in_flight" => Map.fetch!(pool_info, :in_flight),
      "pool_size" => display_value(Map.fetch!(pool_info, :pool_size)),
      # The wrapper module as the VM sees it. `DreamAcceptance.Application`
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
      "type" => display_value(Map.fetch!(lens, :type)),
      "home" => display_value(Map.fetch!(lens, :home)),
      "crate" => crate_panel(Map.fetch!(lens, :crate)),
      # THE sentinel. `unknown` is not `0`, and the panel must not round it to
      # one: DREAM does not attribute system-heap bytes per process, and saying
      # "0 bytes of Rust memory" would be a fabrication with a plausible face.
      "rust_memory" => display_value(Map.fetch!(lens, :rust_memory)),
      "pending" => display_value(Map.fetch!(lens, :pending)),
      # Resource ownership is not attributed per process. Keep the VM's
      # `unknown` sentinel instead of presenting the missing measurement as an
      # empty collection.
      "resources" => display_value(Map.fetch!(lens, :resources)),
      "dangling_imports" => length(Map.fetch!(lens, :dangling_imports)),
      # `ex_tokenize`'s `load_nif` was
      # intercepted at load, and the VM remembers that it was.
      "nif_interceptions" => Enum.map(Map.fetch!(lens, :nif_interceptions), &to_string/1)
    }
  end

  # `crate => #{name => B, version => B}` for a known tier, or the atom
  # `unknown` for a native type the VM does not recognise -- which the panel
  # shows as `unknown` rather than guessing a crate name.
  defp crate_panel(%{name: name, version: version}), do: %{"name" => name, "version" => version}
  defp crate_panel(:unknown), do: %{"name" => "unknown", "version" => "unknown"}

  defp native_crate_panel(%{name: name, source: source}),
    do: %{"name" => to_string(name), "source" => to_string(source)}

  # A `dreamvm:*` introspection value is either a real number the VM tracks or a
  # marked sentinel atom (`unknown` / `undefined`) standing in for a number it
  # does not track. `display_value/1` renders the sentinel as its own name, so the panel
  # can never quietly show a plausible-looking figure where the VM has no answer.
  # The acceptance test checks those values on the rendered page.
  defp display_value(v) when is_integer(v), do: Integer.to_string(v)
  defp display_value(v) when is_binary(v), do: v
  defp display_value(v) when is_atom(v), do: Atom.to_string(v)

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
  # makes it distinguishable from an ordinary completion.
  defp result_tag(freq) when is_map(freq), do: "map"
  defp result_tag(:cancelled), do: "cancelled"
  defp result_tag(_), do: "other"
end
