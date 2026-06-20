defmodule OtpZoo.Counter do
  @moduledoc """
  A GenServer counter that owns an `:ets` table.

  Exercises `handle_call`, `handle_cast`, `handle_info`, `handle_continue`,
  and `terminate`. The ETS table holds a running history of values so we can
  verify the GenServer truly owns table-typed state across the BEAM boundary.
  """
  use GenServer

  # --- client API ---

  def start_link(opts) do
    name = Keyword.get(opts, :name, __MODULE__)
    GenServer.start_link(__MODULE__, opts, name: name)
  end

  def value(server \\ __MODULE__), do: GenServer.call(server, :value)

  def bump(server \\ __MODULE__, by \\ 1), do: GenServer.cast(server, {:bump, by})

  def history(server \\ __MODULE__), do: GenServer.call(server, :history)

  @doc "Ask the server to ping itself; returns once the info message round-trips."
  def ping(server \\ __MODULE__), do: GenServer.call(server, :ping)

  def crash(server \\ __MODULE__), do: GenServer.cast(server, :crash)

  # --- callbacks ---

  @impl true
  def init(opts) do
    start = Keyword.get(opts, :start, 0)
    # handle_continue defers table creation off the init path.
    {:ok, %{count: start, table: nil}, {:continue, :make_table}}
  end

  @impl true
  def handle_continue(:make_table, state) do
    table = :ets.new(:counter_history, [:ordered_set, :private])
    :ets.insert(table, {0, state.count})
    {:noreply, %{state | table: table}}
  end

  @impl true
  def handle_call(:value, _from, state) do
    {:reply, state.count, state}
  end

  def handle_call(:history, _from, state) do
    hist = :ets.tab2list(state.table) |> Enum.map(fn {_seq, v} -> v end)
    {:reply, hist, state}
  end

  def handle_call(:ping, from, state) do
    send(self(), {:pong, from})
    {:noreply, state}
  end

  @impl true
  def handle_cast({:bump, by}, state) do
    new = state.count + by
    seq = :ets.info(state.table, :size)
    :ets.insert(state.table, {seq, new})
    {:noreply, %{state | count: new}}
  end

  def handle_cast(:crash, _state) do
    raise "counter asked to crash"
  end

  @impl true
  def handle_info({:pong, from}, state) do
    GenServer.reply(from, :pong)
    {:noreply, state}
  end

  @impl true
  def terminate(_reason, state) do
    if state.table, do: :ets.delete(state.table)
    :ok
  end
end
