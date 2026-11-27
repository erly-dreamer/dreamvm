import Config

# Defaults shared by the production acceptance suite and the development
# server. The acceptance harness supplies its own listener configuration at
# runtime.
config :dream_acceptance, DreamAcceptanceWeb.Endpoint,
  adapter: Bandit.PhoenixAdapter,
  url: [host: "localhost"],
  http: [ip: {127, 0, 0, 1}, port: 4000],
  # The acceptance harness supplies HTTPS certificates and an ephemeral port
  # through its generated runtime configuration. Keep the source default free
  # of machine-specific certificate paths.
  #
  # https: [
  #   ip: {127, 0, 0, 1},
  #   port: 4001,
  #   cipher_suite: :strong,
  #   keyfile: System.get_env("DREAMVM_ACCEPTANCE_KEYFILE"),
  #   certfile: System.get_env("DREAMVM_ACCEPTANCE_CERTFILE")
  # ],
  secret_key_base: String.duplicate("acceptance-default-secret-not-for-production", 2),
  pubsub_server: DreamAcceptance.PubSub,
  live_view: [signing_salt: "acceptance"],
  server: false

config :phoenix, :json_library, Jason

import_config "#{config_env()}.exs"
