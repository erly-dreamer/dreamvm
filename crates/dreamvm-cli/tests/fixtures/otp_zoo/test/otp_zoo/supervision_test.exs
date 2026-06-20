defmodule OtpZoo.SupervisionTest do
  use ExUnit.Case, async: false

  alias OtpZoo.Counter

  setup do
    # We build our own one_for_one supervisor over a named counter so we can
    # kill the child and assert the supervisor restarts it with a fresh pid.
    children = [
      %{
        id: :counter,
        start: {Counter, :start_link, [[name: :sup_counter, start: 100]]},
        restart: :permanent
      }
    ]

    {:ok, sup} = Supervisor.start_link(children, strategy: :one_for_one)
    on_exit(fn -> if Process.alive?(sup), do: Process.exit(sup, :shutdown) end)
    %{sup: sup}
  end

  test "one_for_one restarts a crashed child with a new pid", %{sup: _sup} do
    pid1 = Process.whereis(:sup_counter)
    assert is_pid(pid1)
    assert Counter.value(:sup_counter) == 100

    ref = Process.monitor(pid1)
    Counter.crash(:sup_counter)
    assert_receive {:DOWN, ^ref, :process, ^pid1, _reason}, 2_000

    # Supervisor restarts it; whereis eventually resolves to a fresh pid.
    pid2 = wait_for_restart(:sup_counter, pid1)
    assert is_pid(pid2)
    assert pid2 != pid1
    assert Counter.value(:sup_counter) == 100
  end

  defp wait_for_restart(name, old_pid, tries \\ 200) do
    case Process.whereis(name) do
      nil ->
        Process.sleep(5)
        wait_for_restart(name, old_pid, tries - 1)

      ^old_pid when tries > 0 ->
        Process.sleep(5)
        wait_for_restart(name, old_pid, tries - 1)

      pid ->
        pid
    end
  end
end
