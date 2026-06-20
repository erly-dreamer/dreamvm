defmodule OtpZoo.Bag do
  @moduledoc "An Agent-backed state holder (a list bag)."
  use Agent

  def start_link(opts) do
    name = Keyword.get(opts, :name, __MODULE__)
    Agent.start_link(fn -> [] end, name: name)
  end

  def add(server \\ __MODULE__, item), do: Agent.update(server, &[item | &1])

  def all(server \\ __MODULE__), do: Agent.get(server, & &1)

  def take(server \\ __MODULE__) do
    Agent.get_and_update(server, fn
      [] -> {nil, []}
      [h | t] -> {h, t}
    end)
  end
end
