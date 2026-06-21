defmodule Fleet.StatemTest do
  use ExUnit.Case, async: true

  setup do
    {:ok, pid} = Fleet.Turnstile.start_link()
    on_exit(fn -> if Process.alive?(pid), do: :gen_statem.stop(pid) end)
    %{pid: pid}
  end

  test "starts locked", %{pid: pid} do
    assert {:locked, _} = Fleet.Turnstile.state(pid)
  end

  test "coin unlocks, push relocks and counts", %{pid: pid} do
    assert :unlocked = Fleet.Turnstile.coin(pid)
    assert {:unlocked, %{coins: 1}} = Fleet.Turnstile.state(pid)
    assert :locked = Fleet.Turnstile.push(pid)
    assert {:locked, %{coins: 1, pushes: 1}} = Fleet.Turnstile.state(pid)
  end

  test "pushing while locked stays locked", %{pid: pid} do
    assert :locked = Fleet.Turnstile.push(pid)
    assert {:locked, %{pushes: 0}} = Fleet.Turnstile.state(pid)
  end
end
