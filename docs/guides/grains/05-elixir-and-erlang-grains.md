# 5. Elixir and Erlang grains

Build a ledger that keeps an account balance on disk, writes a receipt, and
wakes for a scheduled review. You can run the whole ledger in either Erlang
or Elixir, put the worker to sleep between calls, and upgrade accounts that
still have the old snapshot or journal format.

A grain's address pairs an atom naming the registered type with a BEAM
term identifying one instance. Erlang's `{ledger_grain, <<"acct-alice">>}`
and Elixir's `{:ledger_grain, "acct-alice"}` are the same address. Both keys
contain the same binary string. Choose one implementation below and use a
fresh working directory for its first run.

## Implement the ledger in Erlang

Save this module as `ledger_grain.erl`. Like a `gen_server`, it returns a
reply and the next state from a call. DREAM supplies the account ID and
either `fresh` or a restored snapshot when it starts the worker.

```erlang
-module(ledger_grain).
-behaviour(dreamvm_grain).
-export([activate/2, handle_call/3, handle_reminder/2, upcast/2, upcast_entry/2]).

activate(_Id, fresh) -> {ok, #{balance => 0, reviewed => none}};
activate(_Id, {snapshot, State}) -> {ok, State}.

handle_call({deposit, Cents}, _From, #{balance := Old} = State)
  when is_integer(Cents), Cents > 0 ->
    Balance = Old + Cents,
    {reply, Balance, State#{balance := Balance}};
handle_call({receipt, Number}, _From, #{balance := Balance}) when is_integer(Number) ->
    Result = dreamvm_grain:effect(receipt, fun() ->
        Path = "receipt-" ++ integer_to_list(Number) ++ ".txt",
        file:write_file(Path, integer_to_binary(Balance))
    end),
    {reply, Result};
handle_call({review_later, Number}, _From, _State) ->
    Result = dreamvm_grain:schedule_reminder(review, {after_ms, 1000}, Number),
    {reply, Result};
handle_call(inspect_account, _From, State) ->
    {reply, State}.

handle_reminder(#{name := <<"review">>, payload := Number}, State) ->
    {ok, State#{reviewed := Number}}.

upcast(1, Balance) when is_integer(Balance) ->
    {ok, #{balance => Balance, reviewed => none}}.

upcast_entry(1, {credit, Cents}) -> {ok, {deposit, Cents}};
upcast_entry(1, inspect_account) -> {ok, inspect_account}.
```

## Implement the ledger in Elixir

Save this version as `ledger_grain.ex`. The two `activate/2` clauses handle
the same start cases. The callback `handle_reminder/2` receives a map with
the reminder's ID, name, due time in epoch milliseconds, and original payload.

```elixir
defmodule LedgerGrain do
  use DreamVM.Grain
  alias DreamVM.Grain

  @impl true
  def activate(_id, :fresh), do: {:ok, %{balance: 0, reviewed: :none}}
  def activate(_id, {:snapshot, state}), do: {:ok, state}

  @impl true
  def handle_call({:deposit, cents}, _from, state) when is_integer(cents) and cents > 0 do
    balance = state.balance + cents
    {:reply, balance, %{state | balance: balance}}
  end

  def handle_call({:receipt, number}, _from, state) when is_integer(number) do
    result = Grain.effect(:receipt, fn ->
      File.write("receipt-#{number}.txt", Integer.to_string(state.balance))
    end)
    {:reply, result}
  end

  def handle_call({:review_later, number}, _from, _state) do
    {:reply, Grain.schedule_reminder(:review, {:after_ms, 1000}, number)}
  end

  def handle_call(:inspect_account, _from, state), do: {:reply, state}

  @impl true
  def handle_reminder(%{name: "review", payload: number}, state),
    do: {:ok, %{state | reviewed: number}}

  @impl true
  def upcast(1, balance) when is_integer(balance),
    do: {:ok, %{balance: balance, reviewed: :none}}

  @impl true
  def upcast_entry(1, {:credit, cents}), do: {:ok, {:deposit, cents}}
  def upcast_entry(1, :inspect_account), do: {:ok, :inspect_account}
end
```

## Register the type and issue a receipt

With the `dreamvm` CLI installed ([installation guide](../start/01-install.md)),
compile the Erlang module with `dreamvm erlc ledger_grain.erl`, then start
`dreamvm erl -pa .` (`-pa .` adds the current directory to Erlang's code search
path). Register the type once on this node. Its journal lives under
`ledger-data`, so a new VM can find it when you register with the same path.

```erlang
ok = dreamvm_grain:register_type(ledger_grain,
    #{storage_dir => <<"ledger-data">>, durability => journal, schema => 2}).
Key = {ledger_grain, <<"acct-alice">>}.
2500 = dreamvm_grain:call(Key, {deposit, 2500}, #{request_id => 7}).
ok = dreamvm_grain:call(Key, {receipt, 42}, #{request_id => 8}).
{ok, <<"2500">>} = file:read_file("receipt-42.txt").
```

For Elixir, start `dreamvm iex` and compile the module in that shell.
Register it under the type atom `:ledger_grain` with `module: LedgerGrain`.
That lets callers in either language use the short type name.

```elixir
c("ledger_grain.ex")
alias DreamVM.Grain
:ok = Grain.register_type(:ledger_grain,
  module: LedgerGrain, storage_dir: "ledger-data", durability: :journal, schema: 2)
key = {:ledger_grain, "acct-alice"}
2500 = Grain.call(key, {:deposit, 2500}, request_id: 7)
:ok = Grain.call(key, {:receipt, 42}, request_id: 8)
"2500" = File.read!("receipt-42.txt")
```

The file holds Alice's balance in cents. Repeating the deposit with the
same request ID returns 2,500 while that reply is in the grain's retry
history. A different deposit needs its own ID.

The receipt handler uses `effect/2` because replaying a journaled call
would otherwise write the file again. Once the write result is recorded,
replay reuses it. If the machine stops between the file write and its
journal record, the operation can run again. Give each receipt a unique
number across accounts so that retrying writes the same amount to the
same path. Use that stable ID as the idempotency key with an external
receipt service, too.

## Passivate and observe one activation

In the same shell, explicitly put Alice's ledger to sleep. Do this before
scheduling the review so that no reminder can wake her between these calls.

```erlang
{ok, {passivated, Epoch}} = dreamvm_grain:passivate(Key, infinity).
{ok, already_cold} = dreamvm_grain:await_passivation(Key).
{ok, already_cold} = dreamvm_grain:await_passivation(Key, infinity).
#{balance := 2500} = dreamvm_grain:call(Key, inspect_account).
```

Elixir calls the Erlang module directly for these barriers.

```elixir
{:ok, {:passivated, _epoch}} = :dreamvm_grain.passivate(key, :infinity)
{:ok, :already_cold} = :dreamvm_grain.await_passivation(key)
{:ok, :already_cold} = :dreamvm_grain.await_passivation(key, :infinity)
%{balance: 2500} = Grain.call(key, :inspect_account)
```

That epoch identifies the worker that saved the snapshot. The final read
starts a successor from disk and returns the same balance. A barrier that
already observed the older worker completes for that worker even if the
successor is running by the time the caller gets its reply.

From a client, `passivate/2` requests departure and `await_passivation/1,2`
only observes it. The one-argument wait allows 5,000 ms. Both two-argument
forms take a nonnegative timeout in milliseconds or `infinity`. A waiting
BEAM process suspends in a receive without tying up a host thread.

| Erlang pattern | Elixir pattern | Meaning |
| --- | --- | --- |
| `{ok, {passivated, Epoch}}` | `{:ok, {:passivated, epoch}}` | This epoch finished a clean passivation. |
| `{ok, already_cold}` | `{:ok, :already_cold}` | No local resident was present. |
| `{ok, evicted}` | `{:ok, :evicted}` | The worker left without a final save. |
| `{ok, {fenced, Reason}}` | `{:ok, {:fenced, reason}}` | The worker lost authority to continue. |
| `{ok, {migrated, Dest}}` | `{:ok, {:migrated, dest}}` | The worker moved. The destination is a node atom or `undefined` if unknown. |
| `{error, shutdown}` | `{:error, :shutdown}` | The host shut down. |
| `{error, timeout}` | `{:error, :timeout}` | The caller's wait ended. A pending passivation may still finish. |
| `{error, Reason}` | `{:error, reason}` | Another error, such as a failure in the passivation callback. |

## Wake for review and upgrade stored accounts

Ask the worker to schedule the review. The return value contains a reminder
ID. A second later, the runtime can deliver the receipt number even if the
worker that scheduled it has since stopped. Keep the returned ID if another turn may need to cancel the reminder.

```erlang
{ok, _ReminderId} = dreamvm_grain:call(Key, {review_later, 42}).
```

```elixir
{:ok, _reminder_id} = Grain.call(key, {:review_later, 42})
```

Read the account in your shell. Before delivery, `reviewed` still holds
`none`. Read it again after the reminder fires and you'll see `42`.

```erlang
dreamvm_grain:call(Key, inspect_account).
```

```elixir
Grain.call(key, :inspect_account)
```

Restart the VM in the same directory. In IEx, compile the module again
with `c("ledger_grain.ex")`. Repeat the registration and bind the same
key. Reading Alice's account recovers both her balance and the receipt
number.

Suppose version 1 stored only an integer balance and accepted `credit` and
`inspect_account`. The two conversion callbacks in the module do different
jobs. `upcast/2` puts the old balance in the new state map. `upcast_entry/2`
turns an old credit into a deposit before replay. Both advance the record
by one schema version on its next load.

To convert cold accounts before anyone calls them, register version 2,
pause other writers, and run a rewrite for the **type**, in either language.

```erlang
{ok, RewrittenCount} = dreamvm_grain:rewrite(ledger_grain).
```

```elixir
{:ok, rewritten_count} = DreamVM.Grain.rewrite(:ledger_grain)
```

A fresh version 2 store returns zero because its records already have the
new shape. If a rewrite stops with an error, keys already converted stay
converted. Fix the failing conversion and run it again to finish the rest.
