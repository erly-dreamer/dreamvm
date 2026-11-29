defmodule GiftCards.CardGrain do
  @moduledoc """
  One store gift card, addressed by its card id (`{GiftCards.CardGrain, "card-alice"}`).

  DREAM starts the card the first time someone calls it, runs its calls one at
  a time, and writes every committed call to the card's journal under
  `storage_dir`. After a crash or a sleep, the card comes back from that
  journal with the same balance.
  """

  # `durability: :journal` records each committed call, so a crash loses nothing.
  # `reentrancy: :call_chain` lets a transfer call another card and wait for it.
  use DreamVM.Grain,
    durability: :journal,
    reentrancy: :call_chain,
    idle_timeout: 300_000

  alias GiftCards.PosReceipts

  # Called when the card wakes up. `:fresh` means the card has never been
  # used; `{:snapshot, state}` is the state it had when it last went to sleep.
  @impl true
  def activate(card_id, :fresh),
    do: {:ok, %{card_id: card_id, balance: 0, redemptions: 0, last_receipt: nil}}

  def activate(_card_id, {:snapshot, state}), do: {:ok, state}

  # Load money onto the card.
  @impl true
  def handle_call({:top_up, cents}, _from, state) when cents > 0 do
    state = %{state | balance: state.balance + cents}
    {:reply, {:ok, state.balance}, state}
  end

  # Spend money at a till. The point-of-sale receipt is an outside side
  # effect, so it runs inside `effect/2`: DREAM records the receipt id in the
  # journal and hands back that recorded id when it replays this call after a
  # crash, instead of printing a second receipt.
  def handle_call({:redeem, cents, sale_id}, _from, state)
      when cents > 0 and cents <= state.balance do
    receipt =
      DreamVM.Grain.effect(:pos_receipt, fn ->
        PosReceipts.print(sale_id, state.card_id, cents)
      end)

    state = %{
      state
      | balance: state.balance - cents,
        redemptions: state.redemptions + 1,
        last_receipt: receipt
    }

    # An empty card has nothing left to do, so it goes to sleep on disk once
    # this call commits. Calling it again wakes it from that snapshot.
    if state.balance == 0, do: DreamVM.Grain.passivate()

    {:reply, {:ok, %{balance: state.balance, receipt: receipt}}, state}
  end

  def handle_call({:redeem, _cents, _sale_id}, _from, state),
    do: {:reply, {:error, :insufficient_funds}, state}

  # Move money to another card. Save the debit with `put_state/1` before
  # calling the other card, then read the state back with `state/0` after
  # the call, because other calls in the same chain may have changed it.
  # The two cards commit independently. If the other card does not confirm
  # (for example the call times out), it may or may not have been credited,
  # so this card keeps the debit and reports the transfer as unresolved for
  # someone to reconcile.
  def handle_call({:transfer, to_card, cents}, _from, state)
      when cents > 0 and cents <= state.balance do
    :ok = DreamVM.Grain.put_state(%{state | balance: state.balance - cents})

    case DreamVM.Grain.call({__MODULE__, to_card}, {:top_up, cents}, 5_000) do
      {:ok, to_balance} ->
        latest = DreamVM.Grain.state()
        {:reply, {:ok, %{balance: latest.balance, to_balance: to_balance}}}

      other ->
        {:reply, {:error, {:transfer_unresolved, to_card, cents, other}}}
    end
  end

  def handle_call({:transfer, _to_card, _cents}, _from, state),
    do: {:reply, {:error, :insufficient_funds}, state}

  def handle_call(:inspect, _from, state), do: {:reply, {:ok, state}, state}
end
