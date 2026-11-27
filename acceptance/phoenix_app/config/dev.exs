import Config

port =
  "DREAMVM_ACCEPTANCE_RELOAD_PORT"
  |> System.get_env("4000")
  |> String.to_integer()

config :dream_acceptance, DreamAcceptanceWeb.Endpoint,
  http: [ip: {127, 0, 0, 1}, port: port],
  server: true,
  code_reloader: true,
  debug_errors: true,
  check_origin: false,
  reloadable_apps: [:dream_acceptance],
  reloadable_compilers: [:elixir]
