defmodule DreamAcceptance.Application do
  @moduledoc """
  OTP application callback for the DREAM acceptance app.

  The supervision tree carries the two v0.5 cluster headlines: a
  Phoenix.PubSub instance (cross-node broadcast) and a Phoenix.Presence
  tracker (cross-node membership), plus the endpoint. PubSub starts before
  Presence because Presence rides on it, and both start before the endpoint
  so a mounting LiveView always finds them up. This module exists so
  `mix compile` produces a real, bootable `.app` + `ebin` for the code-path
  provisioning step (ADR 0010), and so the boot script has a `mod` callback
  to apply.
  """

  use Application

  @impl true
  def start(_type, _args) do
    children = [
      {Phoenix.PubSub, name: DreamAcceptance.PubSub},
      # Telemetry hit counter -- starts before the endpoint so its handler is
      # attached before any request can emit the feature event.
      DreamAcceptance.FeatureMetrics,
      # Owns the named public ETS table for the Phase-0.5 `/api/work`
      # mixed-workload endpoint; starts before the endpoint so the table
      # exists before any request can touch it.
      DreamAcceptance.WorkTable,
      DreamAcceptanceWeb.Presence,
      DreamAcceptanceWeb.Endpoint
    ]

    opts = [strategy: :one_for_one, name: DreamAcceptance.Supervisor]
    Supervisor.start_link(children, opts)
  end
end
