defmodule SupervisedCounter do
  @moduledoc """
  Calls the supervised Rust counter through the ordinary GenServer API.
  """

  @server :counter

  def increment(by), do: GenServer.call(@server, {:increment, by})
  def value, do: GenServer.call(@server, :get)
  def crash, do: GenServer.call(@server, :crash)
  def pid, do: Process.whereis(@server)
end
