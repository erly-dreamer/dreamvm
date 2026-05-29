defmodule DreamAcceptance.Application do
  @moduledoc """
  OTP application callback for the DREAM acceptance app.

  The supervision tree is intentionally minimal at this skeleton stage: a
  Phoenix.PubSub instance (the v0.5 cluster headline) plus the endpoint. The
  G1 harness fleshes the tree out as the 3-node acceptance test takes shape;
  this module exists so `mix compile` produces a real, bootable `.app` +
  `ebin` for the code-path provisioning step (ADR 0010), and so the boot
  script has a `mod` callback to apply.
  """

  use Application

  @impl true
  def start(_type, _args) do
    children = [
      {Phoenix.PubSub, name: DreamAcceptance.PubSub},
      DreamAcceptanceWeb.Endpoint
    ]

    opts = [strategy: :one_for_one, name: DreamAcceptance.Supervisor]
    Supervisor.start_link(children, opts)
  end
end
