defmodule Fleet.Application do
  @moduledoc """
  Top of the supervision tree for the Fleet sample app.

  Children are ordered so the `rest_for_one` strategy is meaningful: the
  config/metrics substrate boots first, then the registries it underpins,
  then the dynamic + task supervisors that depend on those registries.
  If an early child dies, every child started after it is restarted too --
  the `Fleet.SupervisionTest` "rest_for_one" case asserts exactly that.
  """
  use Application

  @impl true
  def start(_type, _args) do
    Fleet.Metrics.init()

    children = [
      # 1. config substrate: seeds :persistent_term + an ETS cache table.
      Fleet.Config,
      # 2. :unique registry for named workers.
      {Registry, keys: :unique, name: Fleet.Registry.Workers},
      # 3. :duplicate registry for pub/sub style dispatch.
      {Registry, keys: :duplicate, name: Fleet.Registry.Events},
      # 4. shared mutable state.
      {Fleet.Ledger, name: Fleet.Ledger},
      # 5. dynamic workers spawned on demand.
      {DynamicSupervisor, strategy: :one_for_one, name: Fleet.WorkerSup},
      # 6. ad-hoc parallel work.
      {Task.Supervisor, name: Fleet.TaskSup}
    ]

    opts = [strategy: :rest_for_one, name: Fleet.Supervisor]
    Supervisor.start_link(children, opts)
  end
end
