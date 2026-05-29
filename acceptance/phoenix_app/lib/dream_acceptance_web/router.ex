defmodule DreamAcceptanceWeb.Router do
  @moduledoc """
  Router for the acceptance app. Routes the root to a single LiveView so the
  3-node harness has a live page to drive PubSub/Presence assertions against.
  """

  use Phoenix.Router
  import Phoenix.LiveView.Router

  pipeline :browser do
    plug :accepts, ["html"]
  end

  scope "/", DreamAcceptanceWeb do
    pipe_through :browser

    live "/", PageLive, :index
  end
end
