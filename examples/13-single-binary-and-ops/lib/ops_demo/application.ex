defmodule OpsDemo.Application do
  @moduledoc """
  Starts the service: the Rust `TokenVault` under the application supervisor,
  and the session grain type with its storage directory.
  """

  use Application

  @impl true
  def start(_type, _args) do
    # Sessions are saved here. A real deployment points this at a volume.
    storage_dir = Path.join(System.tmp_dir!(), "ops_demo_sessions")
    :ok = OpsDemo.SessionGrain.register_grain(storage_dir: storage_dir)

    children = [
      # `DreamVM.Native.spawn_link/3` starts the Rust service registered as
      # `token_vault` in `native/vault_worker`, passes it the signing key, and
      # registers it under the name `:token_vault`. The supervisor restarts it
      # like any other child.
      %{
        id: :token_vault,
        start:
          {DreamVM.Native, :spawn_link,
           [:token_vault, %{signing_key: signing_key()}, :token_vault]}
      }
    ]

    Supervisor.start_link(children, strategy: :one_for_one, name: OpsDemo.Supervisor)
  end

  # In production the key comes from the environment or a secret store.
  defp signing_key, do: System.get_env("OPS_DEMO_SIGNING_KEY", "dev-signing-key-change-me")
end
