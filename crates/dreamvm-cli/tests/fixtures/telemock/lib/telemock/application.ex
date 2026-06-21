defmodule Telemock.Application do
  @moduledoc false
  use Application

  @impl true
  def start(_type, _args) do
    children = [
      {Registry, keys: :duplicate, name: Telemock.PubSub},
      {Task.Supervisor, name: Telemock.TaskSup},
      {Telemock.Aggregator, name: Telemock.Aggregator}
    ]

    opts = [strategy: :one_for_one, name: Telemock.Supervisor]
    Supervisor.start_link(children, opts)
  end
end
