defmodule DreamVM.Grain do
  @moduledoc """
  Idiomatic Elixir behaviour and facade over DREAM's `:dreamvm_grain` virtual actor runtime.
  """

  @compile {:no_warn_undefined, [:dreamvm_grain]}

  @type grain_key :: {atom(), term()}
  @type restored_state :: :fresh | {:snapshot, term()}
  @type reminder :: %{
          id: non_neg_integer(),
          name: String.t(),
          due_epoch_ms: non_neg_integer(),
          payload: term()
        }
  @type reminder_schedule ::
          {:after_ms, non_neg_integer()}
          | {:one_shot, non_neg_integer()}
          | {:every_ms, pos_integer()}
          | {:repeating, non_neg_integer(), pos_integer()}

  @doc """
  Starts an activation for `id`. Initialize state for `:fresh` or resume
  from the restored state in `{:snapshot, state}`.
  """
  @callback activate(id :: term(), restored :: restored_state()) ::
              {:ok, state :: term()} | {:error, reason :: term()}

  @doc """
  Handles a synchronous request. Return `{:reply, reply}` to keep the current
  state, or `{:reply, reply, state}` to replace it. Unlike `GenServer`,
  `:noreply` and `{:noreply, state}` reply `:ok` immediately. The `from`
  argument identifies the caller and cannot be used to reply later.
  """
  @callback handle_call(req :: term(), from :: term(), state :: term()) ::
              {:reply, term()}
              | {:reply, term(), term()}
              | :noreply
              | {:noreply, term()}
              | {:call_and_continue, grain_key(), term(), timeout(), term()}
              | {:error, term()}

  @doc """
  Handles an asynchronous message. Return `:ok` or `:noreply` to keep the
  current state, or include the new state in either tuple form.
  """
  @callback handle_cast(msg :: term(), state :: term()) ::
              :noreply
              | {:noreply, term()}
              | :ok
              | {:ok, term()}
              | {:call_and_continue, grain_key(), term(), timeout(), term()}

  @doc """
  Handles a due durable reminder. The map contains `:id`, `:name`,
  `:due_epoch_ms` in Unix epoch milliseconds, and `:payload`.
  """
  @callback handle_reminder(reminder :: reminder(), state :: term()) ::
              :noreply | {:noreply, term()} | :ok | {:ok, term()} | {:error, term()}

  @doc """
  Resumes a turn that returned `{:call_and_continue, target, request, timeout, arg}`.
  Receives `{arg, result}` and the latest grain state after the call completes.
  """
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

  @doc """
  Migrates a stored snapshot from an older schema version. Return the updated
  snapshot state or an error to stop the migration.
  """
  @callback upcast(from_schema :: pos_integer(), old_state :: term()) ::
              {:ok, term()} | {:error, term()}

  @doc """
  Migrates an older journal entry before the runtime replays it.
  """
  @callback upcast_entry(from_schema :: pos_integer(), old_entry :: term()) ::
              {:ok, term()} | {:error, term()}

  @doc """
  Reconciles a partition branch with the winning state under availability
  mode. Return the merged state using the branch state and metadata.
  """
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

  Options passed to `use DreamVM.Grain, ...` become defaults that
  `register_type/1` can override. The host ignores unrecognized atom keys.

    * `mode:` selects `:single`, `:stateless_worker` (one worker per
      scheduler), or `{:stateless_worker, max_local_workers}`.
    * `max_concurrent_activations:` caps concurrent activations in single mode.
    * `max_queued_requests:` bounds the per-grain request queue.
    * `durability:` selects `:none`, `:snapshot`, or `:journal`.
    * `journal_filter:` selects `:all` or `:calls_and_reminders_only`.
    * `max_journal_entries_before_snapshot:` sets the journal compaction
      threshold. Use `0` to disable threshold-based snapshots.
    * `dedup_capacity:` limits the request IDs kept for deduplication.
    * `storage_dir:` is the UTF-8 path for this grain type's durable storage.
    * `schema:` is the positive integer schema version of new stored data.
    * `partition:` selects `:consistency`, `{:consistency, lease_ms}`, or
      `:availability`.
    * `lease_ttl:` overrides the consistency lease in positive milliseconds.
    * `reentrancy:` selects `:none`, `:call_chain`, or `:interleave`.
    * `idle_timeout:` is the passivation delay in milliseconds. Use `:none`,
      `:infinity`, or `nil` to disable idle passivation.
    * `drain_window:` sets the time in milliseconds to accept forwarded
      requests after handoff. Use `0` for the default.
    * `module:` selects the callback module and defaults to the grain module.
  """
  defmacro __using__(opts) do
    quote bind_quoted: [opts: opts] do
      @behaviour DreamVM.Grain

      @__dreamvm_grain_opts__ Map.new(opts)

      @doc false
      def __grain_options__, do: @__dreamvm_grain_opts__

      @doc """
      Registers this grain module with the local DREAM grain host. Raises
      `error:{invalid_grain_options, module, value}` if the module redefines
      `__grain_options__/0` to return a non-map.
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
  Registers `grain_type` with default or module-declared options. Raises
  `error:{invalid_grain_options, module, value}` when the module's
  `__grain_options__/0` callback returns a non-map.
  """
  @spec register_type(atom()) :: :ok | {:error, term()}
  def register_type(grain_type), do: :dreamvm_grain.register_type(grain_type)

  @doc """
  Registers `grain_type` with explicit `opts` (keyword list or map). Raises
  `error:{invalid_grain_options, module, value}` when the module's
  `__grain_options__/0` callback returns a non-map.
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

  The options are `timeout:` (milliseconds or `:infinity`) and `request_id:`, which
  deduplicates retries of the same request. Other atom keys are ignored.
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
  Reads the actor's current state cell inside a grain turn. Under reentrant
  modes it picks up writes from turns that ran while this turn was suspended,
  and refreshes the turn's observed revision so returning the reloaded state
  in `{reply, reply, state}` is not rejected as a stale overwrite.
  """
  @spec state() :: term()
  def state, do: :dreamvm_grain.state()

  @doc """
  Updates the actor's state cell inside a grain turn. The update applies
  immediately and advances the state revision, so a suspended outer turn that
  later overwrites it with stale state fails with `reentrant_state_conflict`.
  The updated state persists when the turn commits.
  """
  @spec put_state(term()) :: :ok
  def put_state(new_state), do: :dreamvm_grain.put_state(new_state)

  @doc """
  Persists the current actor state according to the grain's durability: `:none` stores
  nothing, `:snapshot` writes a fenced snapshot before returning, and `:journal` records
  the call and writes the snapshot when the turn commits.
  """
  @spec persist() :: :ok | {:error, term()}
  def persist, do: :dreamvm_grain.persist()

  @doc """
  Updates the actor state cell to `new_state`, then persists it as `persist/0` does.
  """
  @spec persist(term()) :: :ok | {:error, term()}
  def persist(new_state), do: :dreamvm_grain.persist(new_state)

  @doc """
  Executes `fun` once during live execution and replays the recorded result
  during crash recovery. Recording is journal-mode behaviour: under
  `durability: :journal` the result is journaled for replay, while other
  durability modes run `fun` without recording it. `fun` runs before the
  record is journaled, so a crash in that window can leave an external side
  effect applied while replay runs `fun` again: give external effects a
  deterministic idempotency key. A result that cannot be encoded raises
  before any journal I/O, while a journal-write failure stops the activation
  before the turn commits.
  """
  @spec effect(term(), (-> term())) :: term()
  def effect(label, fun), do: :dreamvm_grain.effect(label, fun)

  @doc """
  Schedules a named durable reminder on the active grain and returns its ID.
  The payload is passed to `handle_reminder/2` when the reminder fires.

    * `{:after_ms, delay}` fires once after `delay` milliseconds.
    * `{:one_shot, epoch_ms}` fires once at the given Unix epoch time.
    * `{:every_ms, interval}` fires every `interval` milliseconds, starting
      one interval from now.
    * `{:repeating, first_epoch_ms, interval}` fires first at the given Unix
      epoch time, then every `interval` milliseconds.
  """
  @spec schedule_reminder(atom() | String.t(), reminder_schedule(), term()) ::
          {:ok, non_neg_integer()} | {:error, term()}
  def schedule_reminder(name, schedule, payload),
    do: :dreamvm_grain.schedule_reminder(name, schedule, payload)

  @doc """
  Cancels a previously scheduled durable `reminder_id`.
  """
  @spec cancel_reminder(non_neg_integer()) :: {:ok, boolean()} | {:error, term()}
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
  @spec info() :: map() | {:error, :notsup}
  def info, do: :dreamvm_grain.info()

  @doc """
  Returns observability metadata for `target` (`grain_type` or `{grain_type, id}`).
  """
  @spec info(atom() | grain_key()) :: map() | :undefined | {:error, :notsup}
  def info(target), do: :dreamvm_grain.info(target)
end
