defmodule DreamAcceptance.Application do
  @moduledoc """
  OTP application callback for the DREAM acceptance app.

  The supervision tree carries the two v0.5 cluster headlines: a
  Phoenix.PubSub instance (cross-node broadcast) and a Phoenix.Presence
  tracker (cross-node membership), plus the endpoint. PubSub starts before
  Presence because Presence rides on it, and both start before the endpoint
  so a mounting LiveView always finds them up. This module exists so
  `mix compile` produces a real, bootable `.app` + `ebin` for the code-path
  provisioning step (ADR 0010), and so the boot script has a `mod` callback
  to apply.
  """

  use Application

  @impl true
  def start(_type, _args) do
    children = [
      {Phoenix.PubSub, name: DreamAcceptance.PubSub},
      # Telemetry hit counter -- starts before the endpoint so its handler is
      # attached before any request can emit the feature event.
      DreamAcceptance.FeatureMetrics,
      # Owns the named public ETS table for the Phase-0.5 `/api/work`
      # mixed-workload endpoint; starts before the endpoint so the table
      # exists before any request can touch it.
      DreamAcceptance.WorkTable,
      # The config server the native tier calls (acceptance element 4). An
      # ordinary Elixir GenServer, started before the pool manager because the
      # manager's callbacks call it.
      DreamAcceptance.ConfigServer,
      pool_manager_spec(),
      doc_watcher_spec(),
      DreamAcceptanceWeb.Presence,
      DreamAcceptanceWeb.Endpoint
    ]

    opts = [strategy: :one_for_one, name: DreamAcceptance.Supervisor]
    Supervisor.start_link(children, opts)
  end

  # The Tokenboard pool manager -- acceptance element 2
  # (docs/rust-interop/09-acceptance.md).
  #
  # This child is written in RUST, and nothing about this child spec says so.
  # `dreamvm:spawn_native/3` is start_link-shaped (it links the child to this
  # supervisor inside the spawn and answers `{:ok, pid}`), so a native service is
  # an ordinary MFA child: restart strategy, shutdown escalation and intensity
  # limits are the supervisor's, unchanged. That the spelling below is boring is
  # the entire point of element 2 -- see docs/rust-interop/05-lifecycle.md,
  # "Supervision from the Elixir tree".
  #
  # The `2` is the manager's admission CAPACITY, and it is load-bearing: it flows
  # through `start_link` into the Rust service's `init/1` and decides how many
  # tokenization jobs the LiveView is allowed to run at once. Configuration
  # written in Elixir, enforced in Rust.
  #
  # Starts before the endpoint so a mounting LiveView always finds it up.
  defp pool_manager_spec do
    %{
      id: :pool_manager,
      start: {:dreamvm, :spawn_native, [:pool_manager, 2, :pool_manager]},
      restart: :permanent
    }
  end

  # The Tokenboard doc watcher -- acceptance element 8, the FIBER tier
  # (docs/rust-interop/09-acceptance.md).
  #
  # Compare this spec with `pool_manager_spec/0` above: they are the same spec.
  # The pool manager is a Rust gen_server (a callback table); this one is a Rust
  # COROUTINE -- straight-line blocking-looking code on a VM-owned stack, with
  # locals that live across a blocking receive. Nothing here says so, and
  # `GenServer.call(:doc_watcher, :stats)` cannot tell either. That is element 8.
  #
  # The tier is EXPERIMENTAL and element 8 does not gate the milestone. It is
  # also the one child whose start contract is weaker than a gen_server's: a
  # fiber's `dreamvm:spawn_native` is spawn-shaped, not start_link-shaped -- it
  # answers `{:ok, pid}` as soon as the pid exists, is named and is linked,
  # because the body cannot reach its first receive until the spawning scheduler
  # slot returns. A body that dies before its first receive therefore surfaces as
  # an EXIT on the link an instant later rather than as a failed start. The
  # supervisor handles that correctly (it is an ordinary linked child); it just
  # sees "started, then crashed" where it would have seen "failed to start".
  # Filed in docs/rust-interop/known-issues.md.
  defp doc_watcher_spec do
    %{
      id: :doc_watcher,
      start: {:dreamvm, :spawn_native, [:doc_watcher, [], :doc_watcher]},
      restart: :permanent
    }
  end
end
