import Config

config :phoenix, :json_library, Jason

# A standard Phoenix endpoint on http://127.0.0.1:4000. It serves HTTP only
# under `mix phx.server`, which `dreamvm dev` runs; `dreamvm run` and
# `dreamvm test` drive the dashboard without opening a port.
#
# `url: [host: ...]` must match the address in the browser: Phoenix refuses
# a LiveView WebSocket whose Origin names a different host.
config :pulse, PulseWeb.Endpoint,
  adapter: Bandit.PhoenixAdapter,
  url: [host: "127.0.0.1", port: 4000],
  render_errors: [formats: [html: PulseWeb.ErrorHTML], layout: false],
  http: [ip: {127, 0, 0, 1}, port: 4000],
  secret_key_base: String.duplicate("pulse-example-only-secret", 3),
  live_view: [signing_salt: "pulse-live"],
  pubsub_server: Pulse.PubSub

config :logger, level: :info
