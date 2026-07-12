defmodule SupervisedCounter.Application do
  use Application

  @impl true
  def start(_type, _args) do
    children = [
      # spawn_native/3 has the same start-link shape as an Elixir GenServer
      # child. The supervisor owns its restart policy and receives its exits.
      %{
        id: :counter,
        start: {:dreamvm, :spawn_native, [:supervised_counter, [], :counter]},
        restart: :permanent
      }
    ]

    Supervisor.start_link(children,
      strategy: :one_for_one,
      name: SupervisedCounter.Supervisor
    )
  end
end
