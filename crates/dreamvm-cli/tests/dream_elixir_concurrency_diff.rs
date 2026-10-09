//! Differential sweep of Elixir's concurrency backbone on DREAM vs the pinned
//! OTP 29.0.5 + Elixir 1.20.2.
//!
//! `Task`, `Task.Supervisor`, `GenServer`, `Supervisor`, `DynamicSupervisor`,
//! and `Agent` are the spine of every Elixir application. DREAM runs Elixir's
//! own `.beam` for these modules, so any divergence is an interpreter, BIF, or
//! process-semantics gap -- not a wrapper bug. This battery exercises the edge
//! semantics those wrappers layer on top of the OTP `gen_*` behaviours:
//!
//!   * `Task` -- `async`/`await` (+ timeout -> `exit({:timeout, ...})`),
//!     `await_many`, `yield`/`yield_many` (+ `:timeout` -> `nil`),
//!     `shutdown` (`{:ok,_}`/`{:exit,_}`/`nil`), `async_stream`
//!     (`max_concurrency`, `ordered: false`, `on_timeout: :kill_task`,
//!     `zip_input_on_exit`), `start`, a raising task's `{:exit, {reason, _}}`
//!     propagation to the awaiter, and a plain-`exit` task.
//!   * `Task.Supervisor` -- `async`/`await`, `async_nolink` (+ the `{ref,
//!     result}` and `{:DOWN, ...}` messages), `start_child`, `async_stream`,
//!     `children`, `terminate_child`, and a `:temporary`-default supervised
//!     crash that is NOT restarted.
//!   * `GenServer` -- the callback matrix (`handle_call`/`cast`/`info`/
//!     `continue`/`terminate`/`format_status`), every `{:reply, ...}` and
//!     `{:stop, ...}` reply shape, `:noreply` + `GenServer.reply`, call
//!     timeout / noproc, name registration (local / `{:global, _}` /
//!     `{:via, _, _}`), `multi_call`/`abcast`, and `init` returning `:ignore`
//!     / `{:stop, _}` / `{:ok, _, {:continue, _}}`.
//!   * `Supervisor` -- the strategies (`:one_for_one` / `:one_for_all` /
//!     `:rest_for_one`), the `:restart` x exit-reason matrix
//!     (`:permanent` / `:transient` / `:temporary`), intensity
//!     (`max_restarts` exceeded -> supervisor shutdown), `child_spec/2`,
//!     `which_children` / `count_children` shapes, `start_child`
//!     (+ `{:error, {:already_started, _}}`), and `terminate_child` /
//!     `restart_child` / `delete_child`.
//!   * `DynamicSupervisor` -- `start_child`, `:max_children` ->
//!     `{:error, :max_children}`, `terminate_child` (+ `:not_found`),
//!     `which_children` / `count_children`, and a dynamic crash + restart.
//!   * `Agent` -- `get`/`update`/`get_and_update`/`cast`, the MFA forms,
//!     named registration, `get` timeout -> `exit({:timeout, _})`, and
//!     `stop/2`.
//!
//! ## What is normalised, and why
//!
//! Two classes of output are non-portable by construction and are NOT
//! compat bugs:
//!
//!   1. **Crash-logger reports.** A supervised/awaited process that exits
//!      abnormally emits a multi-line `[error] ... terminating` report to
//!      stdout carrying a live PID, a wall-clock timestamp, and an anonymous-
//!      function hash -- none reproducible across runs or VMs. Every probe
//!      therefore prints `RES: <label> => <value>`, and the comparison keeps
//!      only `RES:`-prefixed lines, dropping the logger noise entirely. The
//!      logical result each probe asserts on (e.g. `{:exit, :bye}`,
//!      `{:down, :boom}`) is captured in the `RES:` line itself.
//!
//!   2. **Atom-keyed `count_children` maps.** `count_children` returns
//!      `%{active:, specs:, supervisors:, workers:}`. OTP iterates atom-keyed
//!      flatmaps in atom-table-index order, which is non-portable and has no
//!      deterministic oracle (see the "Map iteration order is NOT a
//!      BEAM-compat bug" entry in `docs/process/backlog.md`). The probes sort
//!      such maps via `Map.to_list |> Enum.sort` before printing.
//!
//! Every other probe is byte-identical between DREAM and OTP with no
//! normalisation. A FRESH-worktree sweep (2026-06-21) found zero real
//! divergences across all six surfaces; this battery locks that parity in.
//!
//! ## Runtime
//!
//! Each run boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP
//! reference, so this test is slower than the small launcher checks.

mod support;

use support::{elixir_root, otp_root};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// PATH front-loaded with the selected OTP and Elixir installations.
///
/// `bin/elixir` resolves `erl` from PATH, so the matching OTP bin directory
/// must come first. Release preflight verifies both selected versions against
/// `mise.toml`; this helper prevents the child process from switching to an
/// unrelated ambient installation.
fn oracle_path(otp_root: &Path, elixir_root: &Path) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![otp_root.join("bin"), elixir_root.join("bin")];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

/// Wall-clock ceiling for the DREAM leg of the concurrency battery.
///
/// Measured across nine preflight runs: 71, 71, 75, 77, 80, 91, 95, 95s, and
/// 123s on a loaded host. The 120s it replaces sat barely above the observed
/// spread, so a busy afternoon decided the outcome.
///
/// Sized like its siblings: the ceiling fails a hung `dreamvm elixir`, and
/// against a ~80s baseline five minutes is hung.
const DREAM_CONCURRENCY_TIMEOUT: Duration = Duration::from_secs(300);

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

/// Keep only the `RES:` result lines, dropping the interleaved crash-logger
/// reports (live PIDs / timestamps / fun hashes -- non-portable by design).
fn results_only(stdout: &str) -> String {
    stdout
        .lines()
        .filter(|l| l.starts_with("RES:"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The concurrency battery. Each probe prints `RES: <label> => <inspect>`.
/// Process-killing probes use `Task.start`/`Agent.start` (not `*_link`) or
/// `trap_exit` so a crash never tears the runner down. Inspect sorts map keys
/// so complete values compare independently of atom-table insertion order.
const BATTERY: &str = r####"
defmodule B do
  def t(label, fun) do
    res = try do
      v = fun.()
      inspect(v, limit: :infinity, printable_limit: :infinity,
        custom_options: [sort_maps: true])
    rescue
      e -> "RAISE " <> inspect(e.__struct__) <> " " <> Exception.message(e)
    catch
      k, v -> "CATCH " <> inspect({k, v})
    end
    IO.puts("RES: " <> label <> " => " <> res)
  end

  # Poll until `fun` returns a truthy value, up to `ms`.
  #
  # Supervision is asynchronous: a cast that crashes a child is observed by the
  # supervisor, which then restarts (or does not restart) it, all off the
  # calling process. Sleeping a fixed 50 ms and then reading the registry
  # asserts a DEADLINE rather than the behaviour under test, and whichever
  # runtime is slower on the day loses -- which made this battery diverge on
  # sup.one_for_all / sup.temporary_no_restart / sup.intensity_shutdown about
  # one run in nine, the three of them together because a missed restart also
  # keeps max_restarts from being reached.
  #
  # These cases test supervisor SEMANTICS, not latency, so wait for the
  # expected state instead of guessing how long it takes. Both runtimes then
  # settle on the same answer, which is what the differential compares;
  # restart latency belongs in a perf rig, not here.
  def until(fun, ms \\ 2_000) do
    if ms <= 0 do
      fun.()
    else
      case fun.() do
        v when v in [nil, false] ->
          Process.sleep(5)
          until(fun, ms - 5)

        v ->
          v
      end
    end
  end
end

Process.register(self(), :test_collector)

# ============================ Task ============================
B.t("task.async_await", fn -> Task.async(fn -> 1 + 2 end) |> Task.await() end)
B.t("task.async_mfa", fn -> Task.async(Kernel, :+, [40, 2]) |> Task.await() end)
B.t("task.await_many", fn ->
  ts = for n <- 1..3, do: Task.async(fn -> n * 10 end)
  Task.await_many(ts)
end)
B.t("task.await_timeout", fn ->
  t = Task.async(fn -> Process.sleep(500); :late end)
  r = try do
    Task.await(t, 50)
  catch
    :exit, {:timeout, {Task, :await, [_t, 50]}} -> :got_timeout_exit
    :exit, reason -> {:other_exit, reason}
  end
  Task.shutdown(t, :brutal_kill)
  r
end)
B.t("task.yield_ok", fn ->
  t = Task.async(fn -> 7 end)
  Process.sleep(50)
  Task.yield(t, 100)
end)
B.t("task.yield_nil", fn ->
  t = Task.async(fn -> Process.sleep(500); :late end)
  r = Task.yield(t, 50)
  Task.shutdown(t)
  r
end)
B.t("task.yield_many", fn ->
  t1 = Task.async(fn -> 1 end)
  t2 = Task.async(fn -> Process.sleep(500); 2 end)
  Process.sleep(50)
  res = Task.yield_many([t1, t2], 50)
  Task.shutdown(t2)
  Enum.map(res, fn
    {%Task{}, {:ok, v}} -> {:ok, v}
    {%Task{}, nil} -> :pending
    {%Task{}, other} -> other
  end)
end)
B.t("task.shutdown_brutal", fn ->
  t = Task.async(fn -> Process.sleep(500); :late end)
  Task.shutdown(t, :brutal_kill)
end)
B.t("task.shutdown_exit", fn ->
  Process.flag(:trap_exit, true)
  t = Task.async(fn -> exit(:bye) end)
  # Deterministically wait for the task's link-exit to land before shutting
  # down, rather than a wall-clock sleep: under scheduler load a fresh
  # process can take >30ms to even run, which would race a sleep-based probe.
  receive do {:EXIT, pid, :bye} when pid == t.pid -> :ok after 1000 -> :no_exit end
  r = Task.shutdown(t)
  Process.flag(:trap_exit, false)
  r
end)
B.t("task.raise_propagate", fn ->
  Process.flag(:trap_exit, true)
  t = Task.async(fn -> raise "boom" end)
  r = try do
    Task.await(t)
  catch
    :exit, {{%RuntimeError{message: m}, _stack}, {Task, :await, _}} -> {:exit_runtime, m}
    :exit, other -> {:other, other}
  end
  Process.flag(:trap_exit, false)
  r
end)
B.t("task.exit_propagate", fn ->
  Process.flag(:trap_exit, true)
  t = Task.async(fn -> exit(:custom) end)
  r = try do
    Task.await(t)
  catch
    :exit, {reason, {Task, :await, _}} -> {:got, reason}
  end
  Process.flag(:trap_exit, false)
  r
end)
B.t("task.stream_ordered", fn ->
  1..5 |> Task.async_stream(fn x -> x * x end) |> Enum.to_list()
end)
B.t("task.stream_unordered_sorted", fn ->
  1..5
  |> Task.async_stream(fn x -> x * x end, ordered: false)
  |> Enum.map(fn {:ok, v} -> v end)
  |> Enum.sort()
end)
B.t("task.stream_timeout_kill", fn ->
  [10, 500, 10]
  |> Task.async_stream(fn ms -> Process.sleep(ms); ms end, timeout: 100, on_timeout: :kill_task)
  |> Enum.to_list()
end)
B.t("task.stream_zip_input", fn ->
  [10, 999, 20]
  |> Task.async_stream(fn ms -> Process.sleep(ms); ms end,
       timeout: 100, on_timeout: :kill_task, zip_input_on_exit: true)
  |> Enum.to_list()
end)
B.t("task.stream_max_conc", fn ->
  1..4 |> Task.async_stream(fn x -> x end, max_concurrency: 2) |> Enum.to_list()
end)
B.t("task.start_shape", fn ->
  {:ok, pid} = Task.start(fn -> :ok end)
  is_pid(pid)
end)
B.t("task.completed", fn -> Task.completed(:done) |> Task.await() end)

# ======================= Task.Supervisor =======================
{:ok, tsup} = Task.Supervisor.start_link()
B.t("tsup.async_await", fn -> Task.Supervisor.async(tsup, fn -> 6 * 7 end) |> Task.await() end)
B.t("tsup.async_mfa", fn -> Task.Supervisor.async(tsup, Kernel, :+, [1, 2]) |> Task.await() end)
B.t("tsup.start_child", fn ->
  {:ok, pid} = Task.Supervisor.start_child(tsup, fn -> Process.sleep(20) end)
  is_pid(pid)
end)
B.t("tsup.children_count", fn ->
  for _ <- 1..3, do: Task.Supervisor.start_child(tsup, fn -> Process.sleep(100) end)
  B.until(fn -> length(Task.Supervisor.children(tsup)) >= 3 end)
end)
B.t("tsup.async_nolink_ok", fn ->
  task = Task.Supervisor.async_nolink(tsup, fn -> :result end)
  res = Task.await(task)
  ref = task.ref
  down = receive do
    {:DOWN, ^ref, :process, _pid, reason} -> {:down, reason}
  after 200 -> :no_down
  end
  {res, down}
end)
B.t("tsup.async_nolink_crash", fn ->
  task = Task.Supervisor.async_nolink(tsup, fn -> exit(:boom) end)
  ref = task.ref
  receive do
    {:DOWN, ^ref, :process, _pid, reason} -> {:down, reason}
  after 500 -> :no_down
  end
end)
B.t("tsup.async_stream", fn ->
  Task.Supervisor.async_stream(tsup, 1..4, fn x -> x * 2 end) |> Enum.to_list()
end)
B.t("tsup.temporary_default", fn ->
  before = length(Task.Supervisor.children(tsup))
  {:ok, pid} = Task.Supervisor.start_child(tsup, fn -> exit(:crashed) end)
  ref = Process.monitor(pid)
  receive do {:DOWN, ^ref, _, _, _} -> :ok after 500 -> :timeout end
  B.until(fn -> length(Task.Supervisor.children(tsup)) <= before end)
end)
B.t("tsup.terminate_child", fn ->
  {:ok, pid} = Task.Supervisor.start_child(tsup, fn -> Process.sleep(1000) end)
  Task.Supervisor.terminate_child(tsup, pid)
end)

# ========================== GenServer ==========================
defmodule GS do
  use GenServer
  def init(:ignore_me), do: :ignore
  def init({:stop_me, r}), do: {:stop, r}
  def init({:cont, v}), do: {:ok, v, {:continue, :after_init}}
  def init(arg), do: {:ok, arg}

  def handle_continue(:after_init, state), do: {:noreply, Map.put(state, :continued, true)}
  def handle_continue(:after_call, s), do: {:noreply, Map.put(s, :call_continued, true)}

  def handle_call(:get, _from, s), do: {:reply, s, s}
  def handle_call(:slow, from, s) do
    spawn(fn -> Process.sleep(20); GenServer.reply(from, :async_reply) end)
    {:noreply, s}
  end
  def handle_call(:stop_norm, _from, s), do: {:stop, :normal, :stopped_reply, s}
  def handle_call({:reply_cont, v}, _from, s), do: {:reply, v, s, {:continue, :after_call}}
  def handle_call(:reply_hib, _from, s), do: {:reply, :hibernating, s, :hibernate}

  def handle_cast({:put, k, v}, s), do: {:noreply, Map.put(s, k, v)}
  def handle_cast(:stop, s), do: {:stop, :normal, s}

  def handle_info(:tick, s), do: {:noreply, Map.put(s, :ticked, true)}

  def terminate(reason, _s), do: send(:test_collector, {:terminated, reason}); :ok
  def format_status(status), do: Map.put(status, :state, {:redacted, status.state})
end

B.t("gs.init_ignore", fn -> GenServer.start(GS, :ignore_me) end)
B.t("gs.init_stop", fn -> GenServer.start(GS, {:stop_me, :nope}) end)
B.t("gs.init_continue", fn ->
  {:ok, pid} = GenServer.start_link(GS, {:cont, %{}})
  B.until(fn -> m = GenServer.call(pid, :get); m[:continued] && m end)
end)
B.t("gs.call_get", fn ->
  {:ok, pid} = GenServer.start_link(GS, %{a: 1})
  GenServer.call(pid, :get)
end)
B.t("gs.cast_put", fn ->
  {:ok, pid} = GenServer.start_link(GS, %{})
  GenServer.cast(pid, {:put, :x, 9})
  B.until(fn -> m = GenServer.call(pid, :get); m[:x] && m end)
end)
B.t("gs.info_tick", fn ->
  {:ok, pid} = GenServer.start_link(GS, %{})
  send(pid, :tick)
  B.until(fn -> m = GenServer.call(pid, :get); m[:ticked] && m end)
end)
B.t("gs.async_reply", fn ->
  {:ok, pid} = GenServer.start_link(GS, %{})
  GenServer.call(pid, :slow)
end)
B.t("gs.stop_with_reply", fn ->
  {:ok, pid} = GenServer.start_link(GS, %{})
  GenServer.call(pid, :stop_norm)
end)
B.t("gs.reply_continue", fn ->
  {:ok, pid} = GenServer.start_link(GS, %{})
  GenServer.call(pid, {:reply_cont, :rv})
  B.until(fn -> m = GenServer.call(pid, :get); m[:call_continued] && m end)
end)
B.t("gs.reply_hibernate", fn ->
  {:ok, pid} = GenServer.start_link(GS, %{})
  r = GenServer.call(pid, :reply_hib)
  Process.sleep(10)
  {r, GenServer.call(pid, :get)}
end)
B.t("gs.call_timeout", fn ->
  {:ok, pid} = GenServer.start_link(GS, %{})
  try do
    GenServer.call(pid, :slow, 1)
  catch
    :exit, {:timeout, {GenServer, :call, _}} -> :got_call_timeout
    :exit, other -> {:other, other}
  end
end)
B.t("gs.call_noproc", fn ->
  pid = spawn(fn -> :ok end)
  B.until(fn -> not Process.alive?(pid) end)
  try do
    GenServer.call(pid, :get)
  catch
    :exit, {:noproc, {GenServer, :call, _}} -> :got_noproc
    :exit, other -> {:other, other}
  end
end)
B.t("gs.name_local", fn ->
  {:ok, _} = GenServer.start_link(GS, %{n: 1}, name: :gs_named)
  GenServer.call(:gs_named, :get)
end)
B.t("gs.already_started", fn ->
  GenServer.start_link(GS, %{}, name: :gs_dup)
  {:error, {:already_started, pid}} = GenServer.start_link(GS, %{}, name: :gs_dup)
  is_pid(pid)
end)
B.t("gs.name_global", fn ->
  {:ok, _} = GenServer.start_link(GS, %{g: 1}, name: {:global, :gs_glob})
  GenServer.call({:global, :gs_glob}, :get)
end)
B.t("gs.name_via_global", fn ->
  name = {:via, :global, :gs_via}
  {:ok, _} = GenServer.start_link(GS, %{v: 1}, name: name)
  GenServer.call(name, :get)
end)
B.t("gs.terminate_reason", fn ->
  {:ok, pid} = GenServer.start(GS, %{})
  GenServer.cast(pid, :stop)
  receive do
    {:terminated, r} -> r
  after 500 -> :no_terminate
  end
end)
B.t("gs.abcast", fn ->
  {:ok, _} = GenServer.start_link(GS, %{}, name: :gs_ab)
  GenServer.abcast([node()], :gs_ab, {:put, :ab, 1})
end)
B.t("gs.multi_call", fn ->
  {:ok, _} = GenServer.start_link(GS, %{m: 5}, name: :gs_mc)
  GenServer.multi_call([node()], :gs_mc, :get)
end)
B.t("gs.stop", fn ->
  {:ok, pid} = GenServer.start_link(GS, %{})
  GenServer.stop(pid)
end)
B.t("gs.whereis_after_stop", fn ->
  {:ok, _pid} = GenServer.start(GS, %{}, name: :gs_ws)
  GenServer.stop(:gs_ws)
  Process.whereis(:gs_ws)
end)

# ========================== Supervisor =========================
defmodule W do
  use GenServer
  def start_link(arg), do: GenServer.start_link(__MODULE__, arg, name: arg[:name])
  def init(arg), do: {:ok, arg}
  def handle_call(:ping, _f, s), do: {:reply, :pong, s}
  def handle_cast(:crash, s), do: {:stop, :crashed, s}
  def handle_cast(:normal_stop, s), do: {:stop, :normal, s}
  def handle_cast(:shutdown_stop, s), do: {:stop, :shutdown, s}
end

B.t("sup.count_children", fn ->
  children = [%{id: :w1, start: {W, :start_link, [[name: :w1]]}}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
  r = Supervisor.count_children(sup)
  Supervisor.stop(sup)
  Enum.sort(Map.to_list(r))
end)
B.t("sup.which_children", fn ->
  children = [%{id: :w2, start: {W, :start_link, [[name: :w2]]}}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
  r = Supervisor.which_children(sup) |> Enum.map(fn {id, pid, type, mods} -> {id, is_pid(pid), type, mods} end)
  Supervisor.stop(sup)
  r
end)
B.t("sup.start_child_already", fn ->
  children = [%{id: :w3, start: {W, :start_link, [[name: :w3]]}}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
  spec = %{id: :w3, start: {W, :start_link, [[name: :w3b]]}}
  {:error, {:already_started, pid}} = Supervisor.start_child(sup, spec)
  Supervisor.stop(sup)
  is_pid(pid)
end)
B.t("sup.permanent_restart_normal", fn ->
  children = [%{id: :pw, start: {W, :start_link, [[name: :pw]]}, restart: :permanent}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
  p1 = Process.whereis(:pw)
  GenServer.cast(:pw, :normal_stop)
  p2 = B.until(fn -> case Process.whereis(:pw) do p when is_pid(p) and p != p1 -> p; _ -> nil end end)
  restarted = is_pid(p2)
  Supervisor.stop(sup)
  restarted
end)
B.t("sup.transient_normal_no_restart", fn ->
  children = [%{id: :tw, start: {W, :start_link, [[name: :tw]]}, restart: :transient}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
  GenServer.cast(:tw, :normal_stop)
  Process.sleep(50)
  r = Supervisor.count_children(sup)
  Supervisor.stop(sup)
  {Process.whereis(:tw) == nil, r.active}
end)
B.t("sup.transient_abnormal_restart", fn ->
  children = [%{id: :tw2, start: {W, :start_link, [[name: :tw2]]}, restart: :transient}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
  p1 = Process.whereis(:tw2)
  GenServer.cast(:tw2, :crash)
  p2 = B.until(fn -> case Process.whereis(:tw2) do p when is_pid(p) and p != p1 -> p; _ -> nil end end)
  r = is_pid(p2)
  Supervisor.stop(sup)
  r
end)
B.t("sup.transient_shutdown_no_restart", fn ->
  children = [%{id: :tw3, start: {W, :start_link, [[name: :tw3]]}, restart: :transient}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
  GenServer.cast(:tw3, :shutdown_stop)
  r = B.until(fn -> Process.whereis(:tw3) == nil end)
  Supervisor.stop(sup)
  r
end)
B.t("sup.temporary_no_restart", fn ->
  children = [%{id: :tmpw, start: {W, :start_link, [[name: :tmpw]]}, restart: :temporary}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
  GenServer.cast(:tmpw, :crash)
  r = B.until(fn -> Process.whereis(:tmpw) == nil end)
  Supervisor.stop(sup)
  r
end)
B.t("sup.one_for_all", fn ->
  children = [
    %{id: :a1, start: {W, :start_link, [[name: :a1]]}},
    %{id: :a2, start: {W, :start_link, [[name: :a2]]}}
  ]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_all)
  a2_before = Process.whereis(:a2)
  GenServer.cast(:a1, :crash)
  r = B.until(fn ->
    a2_after = Process.whereis(:a2)
    is_pid(a2_after) and a2_after != a2_before
  end)
  Supervisor.stop(sup)
  r
end)
B.t("sup.rest_for_one", fn ->
  children = [
    %{id: :r1, start: {W, :start_link, [[name: :r1]]}},
    %{id: :r2, start: {W, :start_link, [[name: :r2]]}},
    %{id: :r3, start: {W, :start_link, [[name: :r3]]}}
  ]
  {:ok, sup} = Supervisor.start_link(children, strategy: :rest_for_one)
  r1_before = Process.whereis(:r1)
  r3_before = Process.whereis(:r3)
  GenServer.cast(:r2, :crash)
  r3_restarted = B.until(fn ->
    p = Process.whereis(:r3)
    is_pid(p) and p != r3_before
  end)
  r1_same = Process.whereis(:r1) == r1_before
  Supervisor.stop(sup)
  {r1_same, r3_restarted}
end)
B.t("sup.intensity_shutdown", fn ->
  Process.flag(:trap_exit, true)
  children = [%{id: :iw, start: {W, :start_link, [[name: :iw]]}, restart: :permanent}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one, max_restarts: 2, max_seconds: 5)
  # Wait for each restart before crashing again. Polling `whereis` without
  # waiting drops crashes whenever a restart is slower than the sleep, so
  # max_restarts is never exceeded and the supervisor stays up -- the
  # `{:sup_still_alive, true}` divergence this battery used to show.
  for _ <- 1..5 do
    case B.until(fn -> Process.whereis(:iw) end, 500) do
      nil -> :ok
      _ -> GenServer.cast(:iw, :crash)
    end
  end
  _ = B.until(fn -> not Process.alive?(sup) end)
  alive = Process.alive?(sup)
  r = receive do
    {:EXIT, ^sup, reason} -> {:sup_down, reason, alive}
  after 200 -> {:sup_still_alive, alive}
  end
  Process.flag(:trap_exit, false)
  r
end)
B.t("sup.terminate_restart_delete", fn ->
  children = [%{id: :lc, start: {W, :start_link, [[name: :lc]]}}]
  {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
  tr = Supervisor.terminate_child(sup, :lc)
  after_term = Supervisor.which_children(sup) |> Enum.map(fn {id, pid, _, _} -> {id, pid} end)
  rr = Supervisor.restart_child(sup, :lc)
  rr_shape = case rr do {:ok, pid} -> {:ok, is_pid(pid)}; o -> o end
  tr2 = Supervisor.terminate_child(sup, :lc)
  dr = Supervisor.delete_child(sup, :lc)
  cc = Supervisor.count_children(sup) |> Map.to_list() |> Enum.sort()
  Supervisor.stop(sup)
  {tr, after_term, rr_shape, tr2, dr, cc}
end)
B.t("sup.child_spec", fn ->
  # Use a module child (not a literal fun) so the spec is portable: a raw
  # fun reference inspects with a compiler-internal hash that differs across
  # runs and is not a compat signal.
  Supervisor.child_spec({W, [name: :cs_w]}, id: :my_counter, restart: :transient)
end)

# ======================= DynamicSupervisor ======================
defmodule DW do
  use GenServer
  def start_link(arg), do: GenServer.start_link(__MODULE__, arg)
  def init(arg), do: {:ok, arg}
  def handle_cast(:crash, s), do: {:stop, :crashed, s}
end

B.t("dyn.start_child", fn ->
  {:ok, sup} = DynamicSupervisor.start_link(strategy: :one_for_one)
  {:ok, pid} = DynamicSupervisor.start_child(sup, %{id: DW, start: {DW, :start_link, [%{}]}})
  r = is_pid(pid)
  DynamicSupervisor.stop(sup)
  r
end)
B.t("dyn.count", fn ->
  {:ok, sup} = DynamicSupervisor.start_link(strategy: :one_for_one)
  for _ <- 1..3, do: DynamicSupervisor.start_child(sup, %{id: DW, start: {DW, :start_link, [%{}]}})
  r = DynamicSupervisor.count_children(sup)
  DynamicSupervisor.stop(sup)
  Enum.sort(Map.to_list(r))
end)
B.t("dyn.which_children", fn ->
  {:ok, sup} = DynamicSupervisor.start_link(strategy: :one_for_one)
  DynamicSupervisor.start_child(sup, %{id: DW, start: {DW, :start_link, [%{}]}})
  r = DynamicSupervisor.which_children(sup) |> Enum.map(fn {id, pid, type, mods} -> {id, is_pid(pid), type, mods} end)
  DynamicSupervisor.stop(sup)
  r
end)
B.t("dyn.max_children", fn ->
  {:ok, sup} = DynamicSupervisor.start_link(strategy: :one_for_one, max_children: 2)
  r1 = DynamicSupervisor.start_child(sup, %{id: DW, start: {DW, :start_link, [%{}]}})
  r2 = DynamicSupervisor.start_child(sup, %{id: DW, start: {DW, :start_link, [%{}]}})
  r3 = DynamicSupervisor.start_child(sup, %{id: DW, start: {DW, :start_link, [%{}]}})
  res = {elem(r1, 0), elem(r2, 0), r3}
  DynamicSupervisor.stop(sup)
  res
end)
B.t("dyn.terminate_child", fn ->
  {:ok, sup} = DynamicSupervisor.start_link(strategy: :one_for_one)
  {:ok, pid} = DynamicSupervisor.start_child(sup, %{id: DW, start: {DW, :start_link, [%{}]}})
  tr = DynamicSupervisor.terminate_child(sup, pid)
  cc = DynamicSupervisor.count_children(sup)
  tr2 = DynamicSupervisor.terminate_child(sup, pid)
  DynamicSupervisor.stop(sup)
  {tr, cc.active, tr2}
end)
B.t("dyn.crash_restart", fn ->
  {:ok, sup} = DynamicSupervisor.start_link(strategy: :one_for_one)
  spec = %{id: DW, start: {DW, :start_link, [%{}]}, restart: :permanent}
  {:ok, pid} = DynamicSupervisor.start_child(sup, spec)
  GenServer.cast(pid, :crash)
  B.until(fn -> DynamicSupervisor.count_children(sup).active >= 1 end)
  cc = DynamicSupervisor.count_children(sup)
  DynamicSupervisor.stop(sup)
  cc.active
end)

# ============================ Agent ============================
B.t("agent.basic", fn ->
  {:ok, a} = Agent.start_link(fn -> 0 end)
  Agent.update(a, &(&1 + 5))
  r = Agent.get(a, & &1)
  Agent.stop(a)
  r
end)
B.t("agent.get_and_update", fn ->
  {:ok, a} = Agent.start_link(fn -> 10 end)
  r = Agent.get_and_update(a, fn s -> {s, s * 2} end)
  v = Agent.get(a, & &1)
  Agent.stop(a)
  {r, v}
end)
B.t("agent.cast", fn ->
  {:ok, a} = Agent.start_link(fn -> [] end)
  Agent.cast(a, fn s -> [1 | s] end)
  Agent.cast(a, fn s -> [2 | s] end)
  B.until(fn -> length(Agent.get(a, & &1)) == 2 end)
  r = Agent.get(a, & &1)
  Agent.stop(a)
  r
end)
B.t("agent.named", fn ->
  {:ok, _} = Agent.start_link(fn -> %{count: 0} end, name: :my_agent)
  Agent.update(:my_agent, &Map.update!(&1, :count, fn c -> c + 1 end))
  r = Agent.get(:my_agent, & &1.count)
  Agent.stop(:my_agent)
  r
end)
B.t("agent.mfa", fn ->
  {:ok, a} = Agent.start_link(Map, :new, [])
  Agent.update(a, Map, :put, [:k, :v])
  r = Agent.get(a, Map, :get, [:k])
  Agent.stop(a)
  r
end)
B.t("agent.get_timeout", fn ->
  {:ok, a} = Agent.start(fn -> 0 end)
  r = try do
    Agent.get(a, fn _ -> Process.sleep(200); :late end, 10)
  catch
    :exit, {:timeout, _} -> :timeout_exit
  end
  Process.exit(a, :kill)
  r
end)
B.t("agent.stop_reason", fn ->
  {:ok, a} = Agent.start(fn -> 0 end)
  Agent.stop(a, :shutdown)
end)
"####;

#[test]
fn elixir_concurrency_battery_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let script_path = support::tempfile("elixir-concurrency", ".exs", BATTERY);

    // Reference: pinned OTP + Elixir.
    let mut sys = Command::new(elixir_root.join("bin").join("elixir"));
    sys.arg(&script_path)
        .env("PATH", oracle_path(&otp_root, &elixir_root))
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let reference = run_bounded(sys, Duration::from_secs(30));
    assert!(!reference.timed_out, "system elixir timed out");
    assert_eq!(
        reference.code, 0,
        "system elixir stderr:\n{}",
        reference.stderr
    );

    // DREAM consuming the same pinned Elixir ebins.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("elixir")
        .arg(&script_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, DREAM_CONCURRENCY_TIMEOUT);

    assert!(
        !actual.timed_out,
        "dreamvm elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dreamvm elixir stderr:\n{}", actual.stderr);

    let reference_res = results_only(&reference.stdout);
    let actual_res = results_only(&actual.stdout);

    assert_eq!(
        actual_res, reference_res,
        "DREAM Elixir-concurrency output diverged from OTP.\n\
         --- OTP ---\n{reference_res}\n--- DREAM ---\n{actual_res}"
    );
}
