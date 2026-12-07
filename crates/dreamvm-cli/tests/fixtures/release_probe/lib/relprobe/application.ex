defmodule Relprobe.Application do
  @moduledoc false
  use Application

  @impl true
  def start(_type, _args) do
    children = [Relprobe.Server]
    opts = [strategy: :one_for_one, name: Relprobe.Supervisor]
    {:ok, sup} = Supervisor.start_link(children, opts)

    # Emit the boot observations the differential harness diffs DREAM vs OTP on.
    # By the time `start/2` runs, the boot script has already executed
    # `{apply,{'Elixir.Config.Provider',boot,[]}}`, so the runtime config from
    # `config/runtime.exs` is applied and readable via `Application.get_env`.
    # By `start/2` time the release boot has already started the dependency
    # apps (kernel, stdlib, elixir, logger) to `started`; `relprobe` itself is
    # mid-start so it is not yet listed (OTP-faithful -- DREAM must match).
    started = Application.started_applications()
    :io.format(~c"RELBOOT:deps_started=~p~n", [
      Enum.all?([:kernel, :stdlib, :elixir, :logger], fn a ->
        List.keymember?(started, a, 0)
      end)
    ])
    :io.format(~c"RELBOOT:greeting=~p~n", [Relprobe.configured_greeting()])
    :io.format(~c"RELBOOT:server_greeting=~p~n", [Relprobe.Server.greeting()])
    for key <- [:release_only, :overridden] do
      :io.format(~c"RELBOOT:~p=~p~n", [key, Application.get_env(:relprobe, key)])
    end
    :io.format(~c"RELBOOT:kernel_source=~p~n", [:logger.get_primary_config().metadata[:source]])
    {:ok, config_files} = :init.get_argument(:config)
    :io.format(~c"RELBOOT:config_files=~p~n", [length(config_files)])
    :io.format(~c"RELBOOT:module_call=~p~n", [Relprobe.ping()])
    :io.format(~c"RELCONFIG:path=~ts~n", [System.fetch_env!("RELEASE_SYS_CONFIG")])

    # Prove the node stays up then shuts down cleanly: spawn an unlinked process
    # that lets the system settle, then `init:stop/0` (the OTP-faithful clean
    # release shutdown -- exit code 0, applications stopped in reverse order).
    spawn(fn ->
      Process.sleep(300)
      :io.format(~c"RELBOOT:shutdown=clean~n", [])
      :init.stop()
    end)

    {:ok, sup}
  end
end
