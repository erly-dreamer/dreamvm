defmodule PulseWeb.DashboardLive do
  # Binds this Phoenix LiveView module to the Rust `PulseDashboard` view
  # registered under `"pulse_dashboard"`, so multiple Rust and Elixir views
  # can share one `live_session` in `PulseWeb.Router`.
  use DreamVM.LiveView, view: "pulse_dashboard"
end
