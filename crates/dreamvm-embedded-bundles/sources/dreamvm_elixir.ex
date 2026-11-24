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
