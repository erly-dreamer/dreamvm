defmodule OtpZoo.Worker do
  @moduledoc "A pure-ish worker module used through Task.async/await and Task.Supervisor."

  @doc "Sum a range, sleeping a hair so the async path is real."
  def slow_sum(range) do
    Process.sleep(5)
    Enum.sum(range)
  end

  @doc "Square a value (used by Task.Supervisor.async_stream)."
  def square(n), do: n * n
end
