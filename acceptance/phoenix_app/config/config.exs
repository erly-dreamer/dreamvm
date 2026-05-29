import Config

# Minimal endpoint config so the acceptance app compiles and boots. The G1
# harness overrides host/port/secret per node at runtime (or via a generated
# sys.config the code-server ingests via erly-config); these are skeleton
# defaults, not production values.
config :dream_acceptance, DreamAcceptanceWeb.Endpoint,
  url: [host: "localhost"],
  http: [ip: {127, 0, 0, 1}, port: 4000],
  # HTTPS placeholder for G1: the v0.5 headline serves LiveView over TLS.
  # G1 fills in real `keyfile`/`certfile` paths (and per-node port) here or
  # via a generated sys.config the code-server ingests. Left commented so
  # the skeleton boots cleanly without certs present; uncomment + point at
  # real cert material to enable HTTPS.
  #
  # https: [
  #   ip: {127, 0, 0, 1},
  #   port: 4001,
  #   cipher_suite: :strong,
  #   keyfile: System.get_env("DREAM_ACCEPTANCE_KEYFILE"),
  #   certfile: System.get_env("DREAM_ACCEPTANCE_CERTFILE")
  # ],
  secret_key_base: String.duplicate("acceptance-skeleton-secret-not-for-production", 2),
  pubsub_server: DreamAcceptance.PubSub,
  live_view: [signing_salt: "acceptance"],
  server: false

config :phoenix, :json_library, Jason
