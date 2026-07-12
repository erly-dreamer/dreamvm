defmodule SupervisedCounter.Demo do
  @moduledoc """
  Exercises the counter's supervision contract from ordinary Elixir code.
  """

  def run do
    first_pid = SupervisedCounter.pid()
    true = is_pid(first_pid)

    {:count, 41} = SupervisedCounter.increment(41)
    {:count, 41} = SupervisedCounter.value()

    monitor = Process.monitor(first_pid)

    try do
      SupervisedCounter.crash()
      raise "the crash call unexpectedly returned"
    catch
      :exit, _reason -> :ok
    end

    receive do
      {:DOWN, ^monitor, :process, ^first_pid, _reason} -> :ok
    after
      1_000 -> raise "the Rust counter did not exit"
    end

    second_pid = wait_for_restart(first_pid)
    {:count, 0} = SupervisedCounter.value()
    {:count, 1} = SupervisedCounter.increment(1)

    {:ok, first_pid, second_pid}
  end

  defp wait_for_restart(old_pid, attempts \\ 100)

  defp wait_for_restart(_old_pid, 0), do: raise("the supervisor did not restart the counter")

  defp wait_for_restart(old_pid, attempts) do
    case SupervisedCounter.pid() do
      pid when is_pid(pid) and pid != old_pid ->
        pid

      _ ->
        Process.sleep(10)
        wait_for_restart(old_pid, attempts - 1)
    end
  end
end
