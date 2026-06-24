defmodule Relprobe.Server do
  @moduledoc false
  use GenServer

  def start_link(_), do: GenServer.start_link(__MODULE__, :ok, name: __MODULE__)
  def greeting, do: GenServer.call(__MODULE__, :greeting)

  @impl true
  def init(:ok), do: {:ok, %{}}

  @impl true
  def handle_call(:greeting, _from, state) do
    {:reply, Relprobe.configured_greeting(), state}
  end
end
