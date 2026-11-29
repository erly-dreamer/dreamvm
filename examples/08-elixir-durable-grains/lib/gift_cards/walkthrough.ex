defmodule GiftCards.Walkthrough do
  @moduledoc """
  The program `dreamvm run` starts. Each step prints one or two lines.
  """

  alias GiftCards.{CardGrain, PosReceipts}

  @alice {CardGrain, "card-alice"}

  def run do
    # Each run stores its cards in a new directory of its own and removes
    # only that directory when it finishes.
    storage_dir = Path.join(System.tmp_dir!(), "gift-cards-#{System.pid()}-#{System.os_time()}")
    File.mkdir!(storage_dir)
    {:ok, _} = PosReceipts.start_link([])

    try do
      step_1_register_top_up_and_retry(storage_dir)
      step_2_redeem_crash_and_recover()
      step_3_transfer_between_cards()
      step_4_sleep_at_zero_and_wake()
      step_5_grain_counters()
    after
      File.rm_rf!(storage_dir)
    end
  end

  # Step 1: Register the card grain with a storage directory, top up Alice's
  # card, and send the same request again as a retry. The retry carries the
  # same `request_id`, so DREAM returns the first reply instead of adding the
  # money twice.
  defp step_1_register_top_up_and_retry(storage_dir) do
    :ok = CardGrain.register_grain(storage_dir: storage_dir)

    {:ok, balance} = DreamVM.Grain.call(@alice, {:top_up, 5_000}, request_id: 1001)
    {:ok, retried} = DreamVM.Grain.call(@alice, {:top_up, 5_000}, request_id: 1001)
    IO.puts("Step 1: topped up card-alice to #{balance}; the retry also returned #{retried}")
  end

  # Step 2: Redeem at the till, which prints one receipt. Then crash the card
  # process before it saves a snapshot. The next call restores the card from
  # its journal, and the replayed redeem reuses the recorded receipt.
  defp step_2_redeem_crash_and_recover do
    {:ok, %{balance: balance, receipt: receipt}} =
      DreamVM.Grain.call(@alice, {:redeem, 1_800, "sale-7001"})

    IO.puts("Step 2: redeemed 1800, balance #{balance}, receipt #{receipt}")

    simulate_crash(@alice)
    {:ok, card} = DreamVM.Grain.call(@alice, :inspect)

    IO.puts(
      "Step 2: after the crash, balance #{card.balance}, receipt #{card.last_receipt}, " <>
        "till requests #{PosReceipts.requests()}"
    )
  end

  # Step 3: Move 1,200 cents from Alice's card to Bob's. Bob's card wakes up
  # on its first call, and Alice's card waits for Bob's reply. The two cards
  # commit independently: if Bob's card does not answer in time, Alice's card
  # keeps the debit and reports the transfer as unresolved, so it needs to be
  # reconciled.
  defp step_3_transfer_between_cards do
    {:ok, %{balance: alice, to_balance: bob}} =
      DreamVM.Grain.call(@alice, {:transfer, "card-bob", 1_200})

    IO.puts("Step 3: transferred 1200, card-alice #{alice}, card-bob #{bob}")
  end

  # Step 4: Spend the rest of Alice's balance. An empty card goes to sleep,
  # which writes a snapshot and stops its process. Asking for the card again
  # wakes it from that snapshot.
  defp step_4_sleep_at_zero_and_wake do
    :ok =
      await_sleep(@alice, fn -> DreamVM.Grain.call(@alice, {:redeem, 2_000, "sale-7002"}) end)

    %{active_grains: active} = DreamVM.Grain.info(CardGrain)
    IO.puts("Step 4: card-alice is empty and asleep; active cards: #{active}")

    {:ok, card} = DreamVM.Grain.call(@alice, :inspect)
    IO.puts("Step 4: woke card-alice: balance #{card.balance}, redemptions #{card.redemptions}")
  end

  # Step 5: Read the node's grain counters.
  defp step_5_grain_counters do
    info = DreamVM.Grain.info()
    restores = info.fast_lane_restores + info.etf_fallback_restores

    IO.puts(
      "Step 5: activations #{info.total_activations}, passivations #{info.total_passivations}, " <>
        "snapshot restores #{restores}"
    )
  end

  @doc """
  Kills a card's process the way a crash would, without letting it save a
  snapshot, and waits until the process is gone.
  """
  def simulate_crash(card) do
    %{pid: pid} = DreamVM.Grain.info(card)
    ref = Process.monitor(pid)
    Process.exit(pid, :kill)
    await_down(ref, pid, :killed)
  end

  @doc """
  Runs `fun` (a call that makes the card go to sleep) and returns `:ok` once
  the card's process has stopped normally.
  """
  def await_sleep(card, fun) do
    %{pid: pid} = DreamVM.Grain.info(card)
    ref = Process.monitor(pid)
    {:ok, _} = fun.()
    await_down(ref, pid, :normal)
  end

  defp await_down(ref, pid, expected) do
    receive do
      {:DOWN, ^ref, :process, ^pid, ^expected} -> :ok
      {:DOWN, ^ref, :process, ^pid, other} -> raise "card process exited with #{inspect(other)}"
    after
      5_000 -> raise "card process #{inspect(pid)} did not stop within 5 seconds"
    end
  end
end
