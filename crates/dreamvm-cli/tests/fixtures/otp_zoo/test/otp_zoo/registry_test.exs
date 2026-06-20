defmodule OtpZoo.RegistryTest do
  use ExUnit.Case, async: false

  setup do
    name = :"reg_#{System.unique_integer([:positive])}"
    start_supervised!({Registry, keys: :unique, name: name})
    %{registry: name}
  end

  test "register and lookup a unique key", %{registry: reg} do
    {:ok, _} = Registry.register(reg, :alpha, :payload_a)
    assert Registry.lookup(reg, :alpha) == [{self(), :payload_a}]
    assert Registry.lookup(reg, :missing) == []
  end

  test "duplicate registration on a unique key is rejected", %{registry: reg} do
    {:ok, _} = Registry.register(reg, :beta, 1)
    assert {:error, {:already_registered, _pid}} = Registry.register(reg, :beta, 2)
  end

  test "monitor-based cleanup removes entries when the owner dies", %{registry: reg} do
    parent = self()

    owner =
      spawn(fn ->
        {:ok, _} = Registry.register(reg, :owned, :v)
        send(parent, :registered)
        receive do: (:stop -> :ok)
      end)

    assert_receive :registered, 1_000
    assert Registry.lookup(reg, :owned) == [{owner, :v}]

    ref = Process.monitor(owner)
    send(owner, :stop)
    assert_receive {:DOWN, ^ref, :process, ^owner, _}, 1_000

    # Registry uses a process monitor to evict dead owners from its ETS table.
    wait_until(fn -> Registry.lookup(reg, :owned) == [] end)
    assert Registry.lookup(reg, :owned) == []
  end

  test "dispatch invokes the callback with registered entries", %{registry: reg} do
    {:ok, _} = Registry.register(reg, :topic, :p1)
    parent = self()

    Registry.dispatch(reg, :topic, fn entries ->
      for {pid, value} <- entries, do: send(parent, {:dispatched, pid, value})
    end)

    me = self()
    assert_receive {:dispatched, ^me, :p1}, 1_000
  end

  defp wait_until(fun, tries \\ 200) do
    cond do
      fun.() -> :ok
      tries <= 0 -> :ok
      true ->
        Process.sleep(5)
        wait_until(fun, tries - 1)
    end
  end
end
