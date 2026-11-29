defmodule PulseWeb.Application do
  # Starts the processes the dashboard needs, in order.
  use Application

  @impl true
  def start(_type, _args) do
    children = [
      # Phoenix uses PubSub to deliver LiveView messages.
      {Phoenix.PubSub, name: Pulse.PubSub},
      # The Rust `TelemetryCollector` from native/pulse_views. It registers as
      # `:telemetry_collector`, the name the Rust dashboard calls. If it
      # crashes, this supervisor restarts it like any other child.
      %{
        id: :telemetry_collector,
        start: {DreamVM.Native, :spawn_link, [:telemetry_collector, [], :telemetry_collector]}
      },
      PulseWeb.Endpoint
    ]

    Supervisor.start_link(children, strategy: :one_for_one, name: Pulse.Supervisor)
  end
end
