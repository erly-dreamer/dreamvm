defmodule PulseWeb.Router do
  use Phoenix.Router
  import Phoenix.LiveView.Router
  import Phoenix.Controller

  pipeline :browser do
    plug :accepts, ["html"]
    plug :fetch_session
    plug :protect_from_forgery
    plug :put_root_layout, html: {PulseWeb.Layouts, :root}
  end

  scope "/" do
    pipe_through :browser

    # `PulseWeb.DashboardLive` uses `DreamVM.LiveView, view: "pulse_dashboard"`,
    # so Rust and Elixir LiveViews share one standard `live_session`.
    live_session :default do
      live "/", PulseWeb.DashboardLive, :index
    end
  end
end
