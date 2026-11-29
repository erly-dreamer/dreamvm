defmodule GiftCardsTest do
  # The tests share one grain type registration, so they run one at a time.
  use ExUnit.Case, async: false

  alias GiftCards.{CardGrain, PosReceipts, Walkthrough}

  # Every test gets a fresh storage directory and till, and its own card ids.
  @moduletag :tmp_dir
  setup %{tmp_dir: tmp_dir, test: test} do
    :ok = CardGrain.register_grain(storage_dir: tmp_dir)
    start_supervised!(PosReceipts)
    card = fn name -> {CardGrain, "#{name}-#{:erlang.phash2(test)}"} end
    %{card: card}
  end

  test "a card wakes on its first call, and a retried top-up is applied once", %{card: card} do
    alice = card.("alice")
    assert DreamVM.Grain.info(alice) == :undefined
    assert {:ok, 5_000} = DreamVM.Grain.call(alice, {:top_up, 5_000}, request_id: 1)
    assert {:ok, 5_000} = DreamVM.Grain.call(alice, {:top_up, 5_000}, request_id: 1)
    assert %{status: :active, pid: pid} = DreamVM.Grain.info(alice)
    assert is_pid(pid)
    assert {:ok, 6_000} = DreamVM.Grain.call(alice, {:top_up, 1_000}, request_id: 2)
  end

  test "redeeming more than the balance is refused", %{card: card} do
    alice = card.("alice")
    {:ok, _} = DreamVM.Grain.call(alice, {:top_up, 500})
    assert {:error, :insufficient_funds} = DreamVM.Grain.call(alice, {:redeem, 900, "sale-1"})
    assert {:ok, %{balance: 500, redemptions: 0}} = DreamVM.Grain.call(alice, :inspect)
    assert PosReceipts.requests() == 0
  end

  test "a transfer moves money between two cards", %{card: card} do
    {_, bob_id} = bob = card.("bob")
    alice = card.("alice")
    {:ok, _} = DreamVM.Grain.call(alice, {:top_up, 3_000})

    assert {:ok, %{balance: 1_800, to_balance: 1_200}} =
             DreamVM.Grain.call(alice, {:transfer, bob_id, 1_200})

    assert {:error, :insufficient_funds} =
             DreamVM.Grain.call(alice, {:transfer, bob_id, 5_000})

    assert {:ok, %{balance: 1_200}} = DreamVM.Grain.call(bob, :inspect)
  end

  test "after a crash the card replays its journal without a second receipt", %{card: card} do
    alice = card.("alice")
    {:ok, _} = DreamVM.Grain.call(alice, {:top_up, 5_000})
    {:ok, %{receipt: receipt}} = DreamVM.Grain.call(alice, {:redeem, 1_800, "sale-1"})
    assert PosReceipts.requests() == 1

    Walkthrough.simulate_crash(alice)

    assert {:ok, %{balance: 3_200, redemptions: 1, last_receipt: ^receipt}} =
             DreamVM.Grain.call(alice, :inspect)

    assert PosReceipts.requests() == 1
  end

  test "an empty card sleeps on disk and wakes with its state", %{card: card} do
    alice = card.("alice")
    {:ok, _} = DreamVM.Grain.call(alice, {:top_up, 700})
    before = DreamVM.Grain.info()

    assert :ok =
             Walkthrough.await_sleep(alice, fn ->
               DreamVM.Grain.call(alice, {:redeem, 700, "sale-1"})
             end)

    assert DreamVM.Grain.info(alice) == :undefined
    assert {:ok, %{balance: 0, redemptions: 1}} = DreamVM.Grain.call(alice, :inspect)

    after_wake = DreamVM.Grain.info()
    assert after_wake.total_passivations == before.total_passivations + 1

    assert after_wake.fast_lane_restores + after_wake.etf_fallback_restores ==
             before.fast_lane_restores + before.etf_fallback_restores + 1
  end
end
