defmodule Tokenboard.Application do
  use Application

  def start(_, _) do
    port = System.fetch_env!("TOKENBOARD_PORT") |> String.to_integer()
    Application.put_env(:phoenix, :json_library, Jason)

    Application.put_env(:tokenboard, Tokenboard.Endpoint,
      adapter: Bandit.PhoenixAdapter,
      url: [host: "localhost"],
      https: [
        ip: {127, 0, 0, 1},
        port: port,
        certfile: System.fetch_env!("TOKENBOARD_CERT"),
        keyfile: System.fetch_env!("TOKENBOARD_KEY")
      ],
      secret_key_base: String.duplicate("tokenboard-example-not-for-production", 2),
      pubsub_server: Tokenboard.PubSub,
      live_view: [signing_salt: "tokenboard"],
      server: true
    )

    Supervisor.start_link(
      [{Phoenix.PubSub, name: Tokenboard.PubSub}, Tokenboard.Endpoint],
      strategy: :one_for_one,
      name: Tokenboard.Supervisor
    )
  end
end
