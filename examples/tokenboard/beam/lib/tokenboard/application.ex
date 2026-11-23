defmodule Tokenboard.Application do
  use Application

  def start(_, _) do
    port = System.get_env("TOKENBOARD_PORT", "4000") |> String.to_integer()
    Application.put_env(:phoenix, :json_library, Jason)
    # This loopback example's capacity and grace are application policy. Keep
    # connection escalation inside the embedding VM's ordinary five-second drain.
    transport = [num_acceptors: 1, num_connections: 16, shutdown_timeout: 1000]

    listener =
      case System.get_env("TOKENBOARD_CERT") do
        nil ->
          [http: [ip: {127, 0, 0, 1}, port: port, thousand_island_options: transport]]

        cert ->
          [
            https: [
              ip: {127, 0, 0, 1},
              port: port,
              certfile: cert,
              keyfile: System.fetch_env!("TOKENBOARD_KEY"),
              thousand_island_options: transport
            ]
          ]
      end

    Application.put_env(
      :tokenboard,
      Tokenboard.Endpoint,
      [
        adapter: Bandit.PhoenixAdapter,
        url: [host: "localhost"],
        secret_key_base: String.duplicate("tokenboard-example-not-for-production", 2),
        pubsub_server: Tokenboard.PubSub,
        live_view: [signing_salt: "tokenboard"],
        server: true
      ] ++ listener
    )

    Supervisor.start_link(
      [{Phoenix.PubSub, name: Tokenboard.PubSub}, Tokenboard.Endpoint],
      strategy: :one_for_one,
      name: Tokenboard.Supervisor
    )
  end
end
