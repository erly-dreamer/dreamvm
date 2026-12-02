defmodule DreamVM.Grain do
  @moduledoc """
  Idiomatic Elixir behaviour and facade over DREAM's `:dreamvm_grain` virtual actor runtime.
  """

  @compile {:no_warn_undefined, [:dreamvm_grain]}

  @type grain_key :: {atom(), term()}
  @type restored_state :: :fresh | {:snapshot, term()}

  @callback activate(id :: term(), restored :: restored_state()) ::
              {:ok, state :: term()} | {:error, reason :: term()}

  @callback handle_call(req :: term(), from :: term(), state :: term()) ::
              {:reply, term()}
              | {:reply, term(), term()}
              | :noreply
              | {:noreply, term()}
              | {:call_and_continue, grain_key(), term(), timeout(), term()}
              | {:error, term()}

  @callback handle_cast(msg :: term(), state :: term()) ::
              :noreply
              | {:noreply, term()}
              | :ok
              | {:ok, term()}
              | {:call_and_continue, grain_key(), term(), timeout(), term()}

  @callback handle_reminder(reminder :: map(), state :: term()) ::
              :noreply | {:noreply, term()} | :ok | {:ok, term()} | {:error, term()}

  @callback handle_continue(arg :: {term(), term()}, latest_state :: term()) ::
              {:reply, term()}
              | {:reply, term(), term()}
              | :noreply
              | {:noreply, term()}
              | {:call_and_continue, grain_key(), term(), timeout(), term()}
              | {:error, term()}

  @doc """
  Runs before passivation saves the returned state. `{:error, reason}` or a raise
  cancels the passivation, and the grain keeps running.
  """
  @callback passivate(state :: term()) ::
              :ok | {:ok, term()} | {:error, term()}

  @callback upcast(from_schema :: pos_integer(), old_state :: term()) ::
              {:ok, term()} | {:error, term()}

  @callback upcast_entry(from_schema :: pos_integer(), old_entry :: term()) ::
              {:ok, term()} | {:error, term()}

  @callback merge(winner_state :: term(), branch_state :: term(), branch_meta :: map()) ::
              {:ok, term()} | {:error, term()}

  @optional_callbacks [
    handle_cast: 2,
    handle_reminder: 2,
    handle_continue: 2,
    passivate: 1,
    upcast: 2,
    upcast_entry: 2,
    merge: 3
  ]

  @doc """
  Configures the calling module as a `DreamVM.Grain` virtual actor.

  Compile-time options passed to `use DreamVM.Grain, ...` (such as `durability:`,
  `idle_ttl_ms:`, `reentrancy:`, `partition:`, `schema:`, or `store:`) become the
  module's defaults returned by `__grain_options__/0` and merged by `register_type/0,1`.
  """
  defmacro __using__(opts) do
    quote location: :keep,
          bind_quoted: [opts: opts] do
      @behaviour DreamVM.Grain

      @__dreamvm_grain_opts__ Map.new(opts)

      @doc false
      def __grain_options__, do: @__dreamvm_grain_opts__

      @doc """
      Registers this grain module with the local DREAM grain host.
      """
      def register_type(extra_opts \\ %{}) do
        merged = Map.merge(@__dreamvm_grain_opts__, Map.new(extra_opts))
        :dreamvm_grain.register_type(__MODULE__, Map.put_new(merged, :module, __MODULE__))
      end

      @doc """
      Alias for `register_type/1` registering this grain module with the local DREAM grain host.
      """
      def register_grain(extra_opts \\ %{}) do
        register_type(extra_opts)
      end
    end
  end

  @doc """
  Registers `grain_type` with default or module-declared options.
  """
  @spec register_type(atom()) :: :ok | {:error, term()}
  def register_type(grain_type), do: :dreamvm_grain.register_type(grain_type)

  @doc """
  Registers `grain_type` with explicit `opts` (keyword list or map).
  """
  @spec register_type(atom(), keyword() | map()) :: :ok | {:error, term()}
  def register_type(grain_type, opts) when is_list(opts),
    do: :dreamvm_grain.register_type(grain_type, Map.new(opts))

  def register_type(grain_type, opts) when is_map(opts),
    do: :dreamvm_grain.register_type(grain_type, opts)

  @doc """
  Sends a synchronous request to `target` (`{grain_type, id}`).
  """
  @spec call(grain_key(), term()) :: term()
  def call(target, req), do: :dreamvm_grain.call(target, req)

  @doc """
  Sends a synchronous request to `target` (`{grain_type, id}`) with timeout or options.
  """
  @spec call(grain_key(), term(), timeout() | keyword() | map()) :: term()
  def call(target, req, opts) when is_list(opts),
    do: :dreamvm_grain.call(target, req, Map.new(opts))

  def call(target, req, timeout_or_opts),
    do: :dreamvm_grain.call(target, req, timeout_or_opts)

  @doc """
  Sends an asynchronous fire-and-forget message to `target` (`{grain_type, id}`).
  """
  @spec cast(grain_key(), term()) :: :ok | {:error, term()}
  def cast(target, msg), do: :dreamvm_grain.cast(target, msg)

  @doc """
  Reloads the latest actor state inside a grain turn and refreshes `observed_rev`.
  """
  @spec state() :: term()
  def state, do: :dreamvm_grain.state()

  @doc """
  Updates the actor state cell inside a grain turn, advancing `state_rev`.
  """
  @spec put_state(term()) :: :ok
  def put_state(new_state), do: :dreamvm_grain.put_state(new_state)

  @doc """
  Persists a fenced snapshot of the current actor state.
  """
  @spec persist() :: :ok | {:error, term()}
  def persist, do: :dreamvm_grain.persist()

  @doc """
  Updates the actor state cell to `new_state` and persists a fenced snapshot.
  """
  @spec persist(term()) :: :ok | {:error, term()}
  def persist(new_state), do: :dreamvm_grain.persist(new_state)

  @doc """
  Executes `fun` once during live execution and replays its recorded result during crash recovery.
  """
  @spec effect(term(), (-> term())) :: term()
  def effect(label, fun), do: :dreamvm_grain.effect(label, fun)

  @doc """
  Schedules a durable reminder on the active grain.
  """
  @spec schedule_reminder(term(), term(), term()) :: {:ok, non_neg_integer()} | {:error, term()}
  def schedule_reminder(name, schedule, payload),
    do: :dreamvm_grain.schedule_reminder(name, schedule, payload)

  @doc """
  Cancels a previously scheduled durable `reminder_id`.
  """
  @spec cancel_reminder(term()) :: {:ok, boolean()} | {:error, term()}
  def cancel_reminder(reminder_id), do: :dreamvm_grain.cancel_reminder(reminder_id)

  @doc """
  Requests cooperative passivation once the active turn completes.
  """
  @spec passivate() :: :ok
  def passivate, do: :dreamvm_grain.passivate()

  @doc """
  Migrates locally resident grains to `target_node` using live chunked handoff.
  """
  @spec drain(atom() | binary()) :: {:ok, non_neg_integer()} | {:error, term()}
  def drain(target_node), do: :dreamvm_grain.drain(target_node)

  @doc """
  Compacts stored snapshots and journals for `grain_type` to the active schema version.

  On `{:error, reason}`, keys rewritten before the error stay rewritten and a rerun
  skips them, so retry once the cause is fixed.
  """
  @spec rewrite(atom()) :: {:ok, non_neg_integer()} | {:error, term()}
  def rewrite(grain_type), do: :dreamvm_grain.rewrite(grain_type)

  @doc """
  Returns node-wide grain observability counters and Top-K hot grains.
  """
  @spec info() :: map()
  def info, do: :dreamvm_grain.info()

  @doc """
  Returns observability metadata for `target` (`grain_type` or `{grain_type, id}`).
  """
  @spec info(term()) :: term()
  def info(target), do: :dreamvm_grain.info(target)
end
