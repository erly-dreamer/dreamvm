defmodule Fleet.Turnstile do
  @moduledoc """
  A `:gen_statem` (Erlang behaviour driven from Elixir) modelling the classic
  turnstile: `:locked` <-> `:unlocked`. Exercises state_functions callback
  mode, state-enter calls, and `{:keep_state, ...}` / `{:next_state, ...}`
  transitions from Elixir.
  """
  @behaviour :gen_statem

  def start_link(opts \\ []) do
    :gen_statem.start_link(__MODULE__, :ok, opts)
  end

  def coin(pid), do: :gen_statem.call(pid, :coin)
  def push(pid), do: :gen_statem.call(pid, :push)
  def state(pid), do: :gen_statem.call(pid, :get_state)

  @impl :gen_statem
  def callback_mode, do: [:state_functions, :state_enter]

  @impl :gen_statem
  def init(:ok), do: {:ok, :locked, %{coins: 0, pushes: 0}}

  # --- locked ---
  def locked(:enter, _old, data), do: {:keep_state, data}

  def locked({:call, from}, :coin, data) do
    {:next_state, :unlocked, %{data | coins: data.coins + 1},
     [{:reply, from, :unlocked}]}
  end

  def locked({:call, from}, :push, data) do
    {:keep_state, data, [{:reply, from, :locked}]}
  end

  def locked({:call, from}, :get_state, data) do
    {:keep_state, data, [{:reply, from, {:locked, data}}]}
  end

  # --- unlocked ---
  def unlocked(:enter, _old, data), do: {:keep_state, data}

  def unlocked({:call, from}, :push, data) do
    {:next_state, :locked, %{data | pushes: data.pushes + 1},
     [{:reply, from, :locked}]}
  end

  def unlocked({:call, from}, :coin, data) do
    {:keep_state, data, [{:reply, from, :unlocked}]}
  end

  def unlocked({:call, from}, :get_state, data) do
    {:keep_state, data, [{:reply, from, {:unlocked, data}}]}
  end

  @impl :gen_statem
  def terminate(_reason, _state, _data), do: :ok
end
