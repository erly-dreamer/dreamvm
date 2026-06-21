defmodule PlugBandit.Application do
  @moduledoc """
  Boots Bandit serving `PlugBandit.Router` over plain HTTP/1.1 on a loopback
  ephemeral port (`port: 0`), then prints the OS-assigned port on a single
  marker line so the differential driver can discover it:

      PLUG_BANDIT_PORT=<n>

  The driver parses that line, drives real HTTP requests, then halts the node.
  """
  use Application

  @impl true
  def start(_type, _args) do
    children = [
      {Bandit, plug: PlugBandit.Router, scheme: :http, ip: {127, 0, 0, 1}, port: 0}
    ]

    opts = [strategy: :one_for_one, name: PlugBandit.Supervisor]

    case Supervisor.start_link(children, opts) do
      {:ok, sup} ->
        announce_port(sup)
        {:ok, sup}

      other ->
        other
    end
  end

  # Bandit registers its ThousandIsland listener under the child; pull the
  # bound port out of ThousandIsland and print the marker line.
  defp announce_port(sup) do
    port = bound_port(sup)
    IO.puts("PLUG_BANDIT_PORT=#{port}")
  end

  # Bandit's `child_spec` starts a ThousandIsland server supervisor directly,
  # so our top child IS that server -- `ThousandIsland.listener_info/1`
  # resolves it to the bound `{ip, port}`.
  defp bound_port(sup) do
    {_, ti_server, _, _} =
      sup
      |> Supervisor.which_children()
      |> List.first()

    {:ok, {_ip, port}} = ThousandIsland.listener_info(ti_server)
    port
  end
end
