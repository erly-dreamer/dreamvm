defmodule DreamVM do
  @moduledoc """
  Idiomatic Elixir facade over DREAM's `:dreamvm` node-wide diagnostics and request-context interface.
  """

  @compile {:no_warn_undefined, [:dreamvm]}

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
  @spec code_info(module()) :: map() | :undefined
  def code_info(module), do: :dreamvm.code_info(module)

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
  Captures a runtime snapshot using options `opts` (keyword list or map).
  """
  @spec snapshot(keyword() | map() | term()) :: term()
  def snapshot(opts \\ %{})
  def snapshot(opts) when is_list(opts), do: :dreamvm.snapshot(Map.new(opts))
  def snapshot(opts), do: :dreamvm.snapshot(opts)

  @doc """
  Returns incident diagnostics for `incident_id`.
  """
  @spec incident_info(term()) :: term()
  def incident_info(incident_id), do: :dreamvm.incident_info(incident_id)

  @doc """
  Tags the calling process with a route given as an atom, string, or charlist.
  You can also pass a map or keyword list with a `:route` key, or clear the
  context with `false` or `:clear`. Use `%{}` to select the default route.
  """
  @spec context(atom() | String.t() | charlist() | keyword() | map()) ::
          {:ok, pos_integer()} | :ok
  def context([{key, _} | _] = opts) when is_atom(key), do: :dreamvm.context(Map.new(opts))
  def context(route_or_opts), do: :dreamvm.context(route_or_opts)

  @doc """
  Returns causal request-context metadata for `target` (`:self`, a local `pid()`,
  `:all`, or a positive integer context identifier).
  """
  @spec context_info(:self | pid() | :all | pos_integer()) :: term()
  def context_info(target), do: :dreamvm.context_info(target)

  @doc """
  Returns a live snapshot of top processes and allocator stripes.
  """
  @spec top(keyword() | map()) :: map()
  def top(opts \\ %{})
  def top(opts) when is_list(opts), do: :dreamvm.top(Map.new(opts))
  def top(opts), do: :dreamvm.top(opts)
end

defmodule DreamVM.Native do
  @moduledoc """
  Idiomatic Elixir facade over DREAM's `:dreamvm_native` process supervision and state hooks.
  """

  @compile {:no_warn_undefined, [:dreamvm_native]}

  @doc """
  Returns an Elixir `Supervisor` child specification for a registered native Rust child.

  Accepts either a child type atom (for example `:counter`) or a keyword list / map with
  `:type` (required atom), optional `:arg` (default `nil`), optional `:name` (atom),
  optional `:id` (defaults to `:name` or `:type`), optional `:restart` (default `:permanent`),
  and optional `:shutdown` (default `5_000`).
  """
  @spec child_spec(atom() | keyword() | map()) :: map()
  def child_spec(type) when is_atom(type), do: child_spec(type: type)

  def child_spec(opts) when is_list(opts) do
    type = Keyword.fetch!(opts, :type)
    name = Keyword.get(opts, :name)

    %{
      id: Keyword.get(opts, :id, name || type),
      start: {__MODULE__, :start_link, [opts]},
      restart: Keyword.get(opts, :restart, :permanent),
      shutdown: Keyword.get(opts, :shutdown, 5_000),
      type: :worker
    }
  end

  def child_spec(opts) when is_map(opts) do
    type = Map.fetch!(opts, :type)
    name = Map.get(opts, :name)

    %{
      id: Map.get(opts, :id, name || type),
      start: {__MODULE__, :start_link, [opts]},
      restart: Map.get(opts, :restart, :permanent),
      shutdown: Map.get(opts, :shutdown, 5_000),
      type: :worker
    }
  end

  @doc """
  Starts and links a registered native Rust child from an atom type or option keyword list / map.
  """
  @spec start_link(atom() | keyword() | map()) :: {:ok, pid()} | {:error, term()}
  def start_link(type) when is_atom(type), do: :dreamvm_native.spawn_link(type, nil)

  def start_link(opts) when is_list(opts) do
    type = Keyword.fetch!(opts, :type)
    arg = Keyword.get(opts, :arg)

    case Keyword.get(opts, :name) do
      nil -> :dreamvm_native.spawn_link(type, arg)
      name -> :dreamvm_native.spawn_link(type, arg, name)
    end
  end

  def start_link(opts) when is_map(opts) do
    type = Map.fetch!(opts, :type)
    arg = Map.get(opts, :arg)

    case Map.get(opts, :name) do
      nil -> :dreamvm_native.spawn_link(type, arg)
      name -> :dreamvm_native.spawn_link(type, arg, name)
    end
  end

  @doc """
  Spawns and links a registered native Rust service under its `type` atom.
  """
  @spec spawn_link(atom(), term()) :: {:ok, pid()} | {:error, term()}
  def spawn_link(type, arg), do: :dreamvm_native.spawn_link(type, arg)

  @doc """
  Spawns and links a registered native Rust service registered under `registered_name`.
  """
  @spec spawn_link(atom(), term(), registered_name :: atom()) :: {:ok, pid()} | {:error, term()}
  def spawn_link(type, arg, registered_name),
    do: :dreamvm_native.spawn_link(type, arg, registered_name)

  @doc """
  Reads typed state from native process `pid`.
  """
  @spec get_state(pid()) :: term()
  def get_state(pid), do: :dreamvm_native.get_state(pid)

  @doc """
  Reads typed state from native process `pid` with timeout.
  """
  @spec get_state(pid(), timeout()) :: term()
  def get_state(pid, timeout), do: :dreamvm_native.get_state(pid, timeout)

  @doc """
  Inspects native process state for `pid`.

  Returns `{:ok, state}`, `{:opaque, type}`, `{:busy, timeout}`, `:noproc`,
  or `{:error, reason}`.
  """
  @spec inspect_state(pid()) ::
          {:ok, term()} | {:opaque, atom()} | {:busy, timeout()} | :noproc | {:error, term()}
  def inspect_state(pid), do: :dreamvm_native.inspect_state(pid)

  @doc """
  Inspects native process state for `pid` with timeout.

  Returns `{:ok, state}`, `{:opaque, type}`, `{:busy, timeout}`, `:noproc`,
  or `{:error, reason}`.
  """
  @spec inspect_state(pid(), timeout()) ::
          {:ok, term()} | {:opaque, atom()} | {:busy, timeout()} | :noproc | {:error, term()}
  def inspect_state(pid, timeout), do: :dreamvm_native.inspect_state(pid, timeout)

  @doc """
  Returns grouped cohort metadata for all native processes.
  """
  @spec info() :: [map()]
  def info, do: :dreamvm_native.info()

  @doc """
  Returns metadata for native process `pid`.
  """
  @spec info(pid()) :: map() | :undefined
  def info(pid), do: :dreamvm_native.info(pid)

  @doc """
  Returns native resource counters across all registered resource types.
  """
  @spec resource_info() :: map()
  def resource_info, do: :dreamvm_native.resource_info()

  @doc """
  Returns the live and leaked-destructor counts for native resource `label`, or
  `:undefined` when no resource type is registered under that label.
  """
  @spec resource_info(atom()) ::
          %{live: non_neg_integer(), leaked_destructors: non_neg_integer()} | :undefined
  def resource_info(label), do: :dreamvm_native.resource_info(label)
end

defmodule DreamVM.Sim do
  @moduledoc """
  Idiomatic Elixir facade over DREAM's deterministic `:dreamvm_sim` cluster and fault simulator.
  """

  @compile {:no_warn_undefined, [:dreamvm_sim]}

  @doc """
  Returns `true` when running inside deterministic simulation mode.
  """
  @spec active?() :: boolean()
  def active?, do: :dreamvm_sim.is_active()

  @doc """
  Lists simulated cluster node names.
  """
  @spec node_names() :: [atom()] | {:error, :not_in_simulation}
  def node_names, do: :dreamvm_sim.node_names()

  @doc """
  Partitions links between `side_a` and `side_b`.
  """
  @spec partition(term(), term()) :: :ok | {:error, term()}
  def partition(side_a, side_b), do: :dreamvm_sim.partition(side_a, side_b)

  @doc """
  Partitions links between `side_a` and `side_b` with options.

  Pass `asymmetric: true` in a keyword list or `%{asymmetric: true}` as a map
  for a one-way partition. The atom `:asymmetric` also selects this mode.
  Keyword lists also accept `one_way:` as an alias. Supplying both keys or
  an unknown key raises `:badarg`.
  """
  @spec partition(term(), term(), keyword() | map() | atom()) :: :ok | {:error, term()}
  def partition(side_a, side_b, opts) when is_list(opts) do
    case Map.new(opts) do
      %{one_way: _, asymmetric: _} ->
        :erlang.error(:badarg)

      %{one_way: value} = map ->
        normalized = :maps.put(:asymmetric, value, :maps.remove(:one_way, map))
        :dreamvm_sim.partition(side_a, side_b, normalized)

      map ->
        :dreamvm_sim.partition(side_a, side_b, map)
    end
  end

  def partition(side_a, side_b, opts), do: :dreamvm_sim.partition(side_a, side_b, opts)

  @doc """
  Heals all simulated network partitions.
  """
  @spec heal_network() :: :ok | {:error, :not_in_simulation}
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
  Injects a simulated filesystem fault on `node` for paths under `path_prefix`.
  """
  @spec inject_fs_fault(node(), binary() | String.t(), atom()) :: :ok | {:error, term()}
  def inject_fs_fault(node, path_prefix, fault),
    do: :dreamvm_sim.inject_fs_fault(node, path_prefix, fault)

  @doc """
  Checks simulated filesystem fault state for `target`.
  """
  @spec check_fs_fault(term()) :: :ok | {:error, atom()}
  def check_fs_fault(target), do: :dreamvm_sim.check_fs_fault(target)

  @doc """
  Clears all injected simulated filesystem faults.
  """
  @spec clear_fs_faults() :: :ok | {:error, :not_in_simulation}
  def clear_fs_faults, do: :dreamvm_sim.clear_fs_faults()
end

defmodule DreamVM.Debug do
  @moduledoc """
  Idiomatic Elixir facade over DREAM's `:dreamvm_debug` breakpoints, shadow stacks, freeze leases, and state lineage hooks.
  """

  @compile {:no_warn_undefined, [:dreamvm_debug]}

  @doc """
  Reads captured tail-call frames for `target`.
  """
  @spec shadow_stack(term()) :: term()
  def shadow_stack(target), do: :dreamvm_debug.shadow_stack(target)

  @doc """
  Arms or disarms tail-call frame capture on `target` with `opts`.

  Pass `true` to arm with defaults, `false` to disarm, or a map/keyword with
  `:head` (1..256) and/or `:tail` (2..512) frame caps.
  """
  @spec shadow_stack(term(), keyword() | map() | boolean()) :: term()
  def shadow_stack(target, opts) when is_list(opts),
    do: :dreamvm_debug.shadow_stack(target, Map.new(opts))

  def shadow_stack(target, opts), do: :dreamvm_debug.shadow_stack(target, opts)

  @doc """
  Arms or disarms copy-on-write breakpoint trapping on `target`.
  """
  @spec arm_break(pid(), boolean()) :: term()
  def arm_break(target, enable), do: :dreamvm_debug.arm_break(target, enable)

  @doc """
  Enables or disables a line breakpoint in `module` at `line`.
  """
  @spec breakpoint(module(), pos_integer(), boolean()) :: term()
  def breakpoint(module, line, enable), do: :dreamvm_debug.breakpoint(module, line, enable)

  @doc """
  Lists active breakpoints for `module`.
  """
  @spec breakpoints(module()) :: term()
  def breakpoints(module), do: :dreamvm_debug.breakpoints(module)

  @doc """
  Freezes `target` under `scope` (`:process`, `:tree`, or `:node`) with default auto-thaw lease.
  """
  @spec freeze(term(), atom()) :: term()
  def freeze(target, scope), do: :dreamvm_debug.freeze(target, scope)

  @doc """
  Freezes `target` under `scope` with explicit `lease_ms` duration.
  """
  @spec freeze(term(), atom(), pos_integer()) :: term()
  def freeze(target, scope, lease_ms), do: :dreamvm_debug.freeze(target, scope, lease_ms)

  @doc """
  Releases freeze lease `lease_id`.
  """
  @spec thaw(term()) :: term()
  def thaw(lease_id), do: :dreamvm_debug.thaw(lease_id)

  @doc """
  Returns active debug guardrails and freeze leases.
  """
  @spec guardrails() :: term()
  def guardrails, do: :dreamvm_debug.guardrails()

  @doc """
  Arms or disarms state-lineage ring recording on `target`.
  """
  @spec arm_lineage(term(), boolean()) :: term()
  def arm_lineage(target, enable), do: :dreamvm_debug.arm_lineage(target, enable)

  @doc """
  Reads recorded state-lineage transitions for `target`.
  """
  @spec lineage(term()) :: term()
  def lineage(target), do: :dreamvm_debug.lineage(target)

  @doc """
  Arms causal context propagation on a PID or local registered name. Pass a
  route as an atom, string, charlist, or `[route: route]`, or pass `false` to
  disarm propagation.

  An MFA tuple registers an ingress rule. Pass a route, or a map or keyword
  list with optional `:route` and `:ttl_ms` keys.
  """
  @spec arm_context(pid() | atom() | mfa(), atom() | String.t() | charlist() | keyword() | map()) ::
          :ok | :noproc | {:ok, pos_integer()}
  def arm_context({_, _, _} = rule, [{key, _} | _] = opts) when is_atom(key),
    do: :dreamvm_debug.arm_context(rule, Map.new(opts))

  def arm_context(target, [route: route]) when is_pid(target) or is_atom(target),
    do: :dreamvm_debug.arm_context(target, route)

  def arm_context(target_or_rule, route_or_opts),
    do: :dreamvm_debug.arm_context(target_or_rule, route_or_opts)
end
