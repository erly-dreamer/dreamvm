defmodule DreamAcceptanceWeb.Endpoint do
  @moduledoc """
  Phoenix endpoint for the acceptance app.

  The endpoint exposes LiveView, Channels, JSON APIs, and LiveDashboard. In
  development it also places `Phoenix.CodeReloader` before the router so a
  request can compile changed application source.
  """

  use Phoenix.Endpoint, otp_app: :dream_acceptance

  socket("/live", Phoenix.LiveView.Socket)
  socket("/socket", DreamAcceptanceWeb.UserSocket, websocket: true, longpoll: false)

  if code_reloading? do
    plug(Phoenix.CodeReloader)
  end

  plug(DreamAcceptanceWeb.Router)
end
