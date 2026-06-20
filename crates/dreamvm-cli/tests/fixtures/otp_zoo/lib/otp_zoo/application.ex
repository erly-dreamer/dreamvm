defmodule OtpZoo.Application do
  @moduledoc false
  use Application

  @impl true
  def start(_type, _args) do
    children = [
      {Registry, keys: :unique, name: OtpZoo.Registry},
      {Task.Supervisor, name: OtpZoo.TaskSup},
      {OtpZoo.Bag, name: OtpZoo.Bag},
      {OtpZoo.Counter, name: OtpZoo.Counter, start: 0}
    ]

    opts = [strategy: :one_for_one, name: OtpZoo.Supervisor]
    Supervisor.start_link(children, opts)
  end
end
