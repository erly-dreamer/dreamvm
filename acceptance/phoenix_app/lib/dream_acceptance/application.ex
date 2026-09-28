defmodule DreamAcceptance.Application do
  @moduledoc """
  OTP application callback for the DREAM acceptance app.

  The supervision tree starts Phoenix.PubSub, Phoenix.Presence, the endpoint,
  and the BEAM services used by the acceptance routes. PubSub starts before
  Presence, and application services start before the endpoint.
  """

  use Application

  @impl true
  def start(_type, _args) do
    children = [
      {Phoenix.PubSub, name: DreamAcceptance.PubSub},
      # Telemetry hit counter starts before the endpoint so its handler is
      # attached before any request can emit the feature event.
      DreamAcceptance.FeatureMetrics,
      # Owns the named public ETS table used by `/api/work`.
      DreamAcceptance.WorkTable,
      DreamAcceptanceWeb.Presence,
      DreamAcceptanceWeb.Endpoint
    ]

    opts = [strategy: :one_for_one, name: DreamAcceptance.Supervisor]
    Supervisor.start_link(children, opts)
  end
end
