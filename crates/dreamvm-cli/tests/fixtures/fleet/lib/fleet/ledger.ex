defmodule Fleet.Ledger do
  @moduledoc "Shared running total of completed-job cost, held in an Agent."
  use Agent

  def start_link(opts) do
    name = Keyword.fetch!(opts, :name)
    Agent.start_link(fn -> 0 end, name: name)
  end

  def add(server \\ __MODULE__, amount), do: Agent.update(server, &(&1 + amount))
  def total(server \\ __MODULE__), do: Agent.get(server, & &1)
  def reset(server \\ __MODULE__), do: Agent.update(server, fn _ -> 0 end)
end
