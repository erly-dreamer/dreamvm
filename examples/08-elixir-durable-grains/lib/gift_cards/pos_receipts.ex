defmodule GiftCards.PosReceipts do
  @moduledoc """
  A stand-in for the store's point-of-sale system, which prints receipts.

  It counts every print request it receives, so the walkthrough and tests can
  show that a card replaying its journal after a crash does not contact the
  till a second time. Like a real payment API, it also takes an idempotency
  key (the sale id) and returns the existing receipt if the same sale arrives
  twice.
  """

  use Agent

  def start_link(_opts) do
    Agent.start_link(fn -> %{receipts: %{}, requests: 0} end, name: __MODULE__)
  end

  @doc "Prints a receipt for `sale_id`, or returns the one already printed for it."
  def print(sale_id, card_id, cents) do
    Agent.get_and_update(__MODULE__, fn log ->
      requests = log.requests + 1

      case log.receipts do
        %{^sale_id => receipt} ->
          {receipt, %{log | requests: requests}}

        receipts ->
          receipt = "rcpt-#{map_size(receipts) + 1}-#{card_id}-#{cents}"
          {receipt, %{log | receipts: Map.put(receipts, sale_id, receipt), requests: requests}}
      end
    end)
  end

  @doc "How many print requests the till has received."
  def requests, do: Agent.get(__MODULE__, & &1.requests)
end
