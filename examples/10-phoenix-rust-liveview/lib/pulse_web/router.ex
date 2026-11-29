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

    # `DreamVM.LiveView.Adapter` is an ordinary LiveView module that hands
    # every callback to the Rust view named in the session. "pulse_dashboard"
    # matches `PulseDashboard::NAME` in native/pulse_views.
    live_session :pulse, session: %{"dreamvm_view" => "pulse_dashboard"} do
      live "/", DreamVM.LiveView.Adapter
    end
  end
end
