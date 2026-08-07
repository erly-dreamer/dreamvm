defmodule DreamAcceptance.Application do
  @moduledoc """
  OTP application callback for the DREAM acceptance app.

  The supervision tree starts Phoenix.PubSub, Phoenix.Presence, the endpoint,
  and the native services used by Tokenboard. PubSub starts before Presence,
  and the application services start before the endpoint, so a mounting
  LiveView can use them immediately.
  """

  use Application

  @impl true
  def start(_type, _args) do
    # Load the DREAM-shipped LiveView adapter before the endpoint starts so
    # the `/counter` route (the Rust counter view) can mount immediately.
    load_dreamvm_liveview_adapter()

    children =
      [
        {Phoenix.PubSub, name: DreamAcceptance.PubSub},
        # Telemetry hit counter -- starts before the endpoint so its handler is
        # attached before any request can emit the feature event.
        DreamAcceptance.FeatureMetrics,
        # Owns the named public ETS table used by `/api/work`.
        DreamAcceptance.WorkTable,
        # The ordinary Elixir GenServer called by native code. It starts before
        # the pool manager because the manager's callbacks use it.
        DreamAcceptance.ConfigServer
      ] ++
        native_child_specs() ++
        [
          DreamAcceptanceWeb.Presence,
          DreamAcceptanceWeb.Endpoint
        ]

    opts = [strategy: :one_for_one, name: DreamAcceptance.Supervisor]
    Supervisor.start_link(children, opts)
  end

  # Native services are additive DREAM extensions. The C BEAM differential
  # oracle runs the same application modules but cannot provide
  # `dreamvm:spawn_native/3`, so it keeps the shared Phoenix tree and omits the
  # DREAM-only children.
  defp native_child_specs do
    if :erlang.function_exported(:dreamvm, :spawn_native, 3) do
      [pool_manager_spec(), doc_watcher_spec()]
    else
      []
    end
  end

  # This child is implemented in Rust, but uses an ordinary OTP child spec.
  # `dreamvm:spawn_native/3` is start_link-shaped (it links the child to this
  # supervisor inside the spawn and answers `{:ok, pid}`), so a native service is
  # an ordinary MFA child: restart strategy, shutdown escalation and intensity
  # limits remain the supervisor's responsibility.
  #
  # The `2` is the manager's admission capacity. It flows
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

  # Compare this spec with `pool_manager_spec/0` above: they are the same spec.
  # The pool manager is a Rust gen_server (a callback table); this one is a Rust
  # fiber: straight-line blocking-looking code on a VM-owned stack, with
  # locals that live across a blocking receive. Nothing here says so, and
  # `GenServer.call(:doc_watcher, :stats)` uses the same protocol.
  #
  # The tier is experimental. Its start contract is weaker than a gen server's: a
  # fiber's `dreamvm:spawn_native` is spawn-shaped, not start_link-shaped -- it
  # answers `{:ok, pid}` as soon as the pid exists, is named and is linked,
  # because the body cannot reach its first receive until the spawning scheduler
  # slot returns. A body that dies before its first receive therefore surfaces as
  # an EXIT on the link an instant later rather than as a failed start. The
  # supervisor handles that correctly (it is an ordinary linked child); it just
  # sees "started, then crashed" where it would have seen "failed to start".
  # Filed in docs/process/rust-interop-known-issues.md.
  defp doc_watcher_spec do
    %{
      id: :doc_watcher,
      start: {:dreamvm, :spawn_native, [:doc_watcher, [], :doc_watcher]},
      restart: :permanent
    }
  end

  # `DreamVM.LiveView.Adapter` is BEAM code shipped inside the DREAM runtime
  # (crates/dreamvm-liveview), not compiled into this app: the
  # `dreamvm_liveview:adapter_beam/0` BIF hands back the compiled module and
  # `:code.load_binary/3` installs it. Serving `/counter` requires a runtime
  # that links a crate registering the `"counter"` view (the assembled
  # Tokenboard executables do). Runtimes without the LiveView surface -- the
  # plain `dreamvm` binary, the in-process dreamvm test harnesses, and the
  # C-BEAM differential oracle -- have no `:dreamvm_liveview` module; the
  # app must still boot there, so `undef` leaves `/counter` unroutable
  # instead of failing application start.
  defp load_dreamvm_liveview_adapter do
    beam = :dreamvm_liveview.adapter_beam()

    {:module, DreamVM.LiveView.Adapter} =
      :code.load_binary(DreamVM.LiveView.Adapter, ~c"dreamvm_liveview_adapter", beam)

    :ok
  catch
    :error, :undef -> :ok
  end
end
