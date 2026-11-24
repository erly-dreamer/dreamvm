defmodule DreamVm do
  @moduledoc """
  Idiomatic Elixir facade over DREAM's `:dreamvm` runtime interface.
  """

  @compile {:no_warn_undefined, [:dreamvm]}

  @doc """
  Spawns a registered native Rust service or actor module.
  """
  @spec spawn_native(module(), term()) :: pid()
  def spawn_native(module, arg), do: :dreamvm.spawn_native(module, arg)

  @doc """
  Spawns a registered native Rust service or actor module with options.
  """
  @spec spawn_native(module(), term(), term()) :: pid()
  def spawn_native(module, arg, opts), do: :dreamvm.spawn_native(module, arg, opts)

  @doc """
  Returns DREAM runtime build metadata.
  """
  @spec build_info() :: map()
  def build_info, do: :dreamvm.build_info()

  @doc """
  Returns loaded code and JIT compilation metadata for all modules.
  """
  @spec code_info() :: map()
  def code_info, do: :dreamvm.code_info()

  @doc """
  Returns loaded code and JIT compilation metadata for `module`.
  """
  @spec code_info(module()) :: map()
  def code_info(module), do: :dreamvm.code_info(module)

  @doc """
  Returns global runtime resource usage counters.
  """
  @spec resource_info() :: map()
  def resource_info, do: :dreamvm.resource_info()

  @doc """
  Returns runtime resource usage counters for `target`.
  """
  @spec resource_info(term()) :: map()
  def resource_info(target), do: :dreamvm.resource_info(target)

  @doc """
  Returns blocking pool queue depth and worker statistics.
  """
  @spec blocking_pool_info() :: map()
  def blocking_pool_info, do: :dreamvm.blocking_pool_info()

  @doc """
  Returns a compatibility report summarizing OTP surface support.
  """
  @spec compat_report() :: map()
  def compat_report, do: :dreamvm.compat_report()

  @doc """
  Returns registered native actor and service descriptors.
  """
  @spec native_info() :: map()
  def native_info, do: :dreamvm.native_info()

  @doc """
  Returns native actor and service metadata for `target`.
  """
  @spec native_info(term()) :: map()
  def native_info(target), do: :dreamvm.native_info(target)

  @doc """
  Captures a runtime snapshot for `target`.
  """
  @spec snapshot(term()) :: term()
  def snapshot(target), do: :dreamvm.snapshot(target)

  @doc """
  Returns incident diagnostics for `target`.
  """
  @spec incident_info(term()) :: term()
  def incident_info(target), do: :dreamvm.incident_info(target)

  @doc """
  Returns a live snapshot of top processes and allocator stripes.
  """
  @spec top(map()) :: map()
  def top(opts \\ %{}), do: :dreamvm.top(opts)
end

defmodule DreamVm.Native do
  @moduledoc """
  Idiomatic Elixir facade over DREAM's `:dreamvm_native` process supervision and state hooks.
  """

  @compile {:no_warn_undefined, [:dreamvm_native]}

  @doc """
  Spawns and links a registered native process.
  """
  @spec spawn_link(module(), term()) :: pid()
  def spawn_link(module, arg), do: :dreamvm_native.spawn_link(module, arg)

  @doc """
  Spawns and links a registered native process with options.
  """
  @spec spawn_link(module(), term(), term()) :: pid()
  def spawn_link(module, arg, opts), do: :dreamvm_native.spawn_link(module, arg, opts)

  @doc """
  Returns native runtime build metadata.
  """
  @spec build_info() :: map()
  def build_info, do: :dreamvm_native.build_info()

  @doc """
  Reads typed state from native process `pid`.
  """
  @spec get_state(pid()) :: term()
  def get_state(pid), do: :dreamvm_native.get_state(pid)

  @doc """
  Reads typed state from native process `pid` with timeout or options.
  """
  @spec get_state(pid(), term()) :: term()
  def get_state(pid, opts), do: :dreamvm_native.get_state(pid, opts)

  @doc """
  Inspects native process state for `pid`.
  """
  @spec inspect_state(pid()) :: term()
  def inspect_state(pid), do: :dreamvm_native.inspect_state(pid)

  @doc """
  Inspects native process state for `pid` with options.
  """
  @spec inspect_state(pid(), term()) :: term()
  def inspect_state(pid, opts), do: :dreamvm_native.inspect_state(pid, opts)

  @doc """
  Returns metadata for all native processes.
  """
  @spec info() :: map()
  def info, do: :dreamvm_native.info()

  @doc """
  Returns metadata for native target `target`.
  """
  @spec info(term()) :: map()
  def info(target), do: :dreamvm_native.info(target)

  @doc """
  Returns native process resource counters.
  """
  @spec resource_info() :: map()
  def resource_info, do: :dreamvm_native.resource_info()

  @doc """
  Returns native process resource counters for `target`.
  """
  @spec resource_info(term()) :: map()
  def resource_info(target), do: :dreamvm_native.resource_info(target)
end

defmodule DreamVm.Sim do
  @moduledoc """
  Idiomatic Elixir facade over DREAM's deterministic `:dreamvm_sim` cluster and fault simulator.
  """

  @compile {:no_warn_undefined, [:dreamvm_sim, {:dreamvm_sim, :clear_fs_faults, 0}]}

  @doc """
  Returns `true` when running inside deterministic simulation mode.
  """
  @spec active?() :: boolean()
  def active?, do: :dreamvm_sim.is_active()

  @doc """
  Returns `true` when deterministic simulation mode is active.
  """
  @spec is_active() :: boolean()
  def is_active, do: :dreamvm_sim.is_active()

  @doc """
  Lists simulated cluster node names.
  """
  @spec node_names() :: [atom()]
  def node_names, do: :dreamvm_sim.node_names()

  @doc """
  Partitions links between `side_a` and `side_b`.
  """
  @spec partition(term(), term()) :: :ok | {:error, term()}
  def partition(side_a, side_b), do: :dreamvm_sim.partition(side_a, side_b)

  @doc """
  Partitions links between `side_a` and `side_b` with options.
  """
  @spec partition(term(), term(), term()) :: :ok | {:error, term()}
  def partition(side_a, side_b, opts), do: :dreamvm_sim.partition(side_a, side_b, opts)

  @doc """
  Heals all simulated network partitions.
  """
  @spec heal_network() :: :ok
  def heal_network, do: :dreamvm_sim.heal_network()

  @doc """
  Resets link state between `from_node` and `to_node`.
  """
  @spec reset_link(atom(), atom()) :: :ok | {:error, term()}
  def reset_link(from_node, to_node), do: :dreamvm_sim.reset_link(from_node, to_node)

  @doc """
  Sets synthetic one-way latency between `from_node` and `to_node`.
  """
  @spec set_link_delay(atom(), atom(), non_neg_integer()) :: :ok | {:error, term()}
  def set_link_delay(from_node, to_node, delay_ms),
    do: :dreamvm_sim.set_link_delay(from_node, to_node, delay_ms)

  @doc """
  Advances simulated clock by `ms` milliseconds.
  """
  @spec advance_time(non_neg_integer()) :: :ok | {:error, term()}
  def advance_time(ms), do: :dreamvm_sim.advance_time(ms)

  @doc """
  Injects a simulated filesystem fault.
  """
  @spec inject_fs_fault(term(), term(), term()) :: :ok | {:error, term()}
  def inject_fs_fault(target, op, action), do: :dreamvm_sim.inject_fs_fault(target, op, action)

  @doc """
  Checks or clears simulated filesystem fault state for `target`.
  """
  @spec check_fs_fault(term()) :: term()
  def check_fs_fault(target), do: :dreamvm_sim.check_fs_fault(target)

  @doc """
  Clears all injected simulated filesystem faults.
  """
  @spec clear_fs_faults() :: :ok
  def clear_fs_faults, do: :dreamvm_sim.clear_fs_faults()
end

defmodule DreamVm.Grain do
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
  Configures the calling module as a `DreamVm.Grain` virtual actor.
  """
  defmacro __using__(opts) do
    quote location: :keep, bind_quoted: [opts: opts] do
      @behaviour DreamVm.Grain

      @__dreamvm_grain_opts__ Map.new(opts)

      @doc false
      def __grain_options__, do: @__dreamvm_grain_opts__

      @doc """
      Registers this grain module with the local DREAM grain host.
      """
      def register_grain(extra_opts \\ %{}) do
        merged = Map.merge(@__dreamvm_grain_opts__, Map.new(extra_opts))
        :dreamvm_grain.register_type(__MODULE__, Map.put_new(merged, :module, __MODULE__))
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
