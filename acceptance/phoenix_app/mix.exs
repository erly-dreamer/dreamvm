defmodule DreamAcceptance.MixProject do
  use Mix.Project

  # A small Phoenix LiveView application used by DREAM's single-node and
  # clustered integration tests.
  #
  # Release acceptance compiles this project through `dreamvm build` and packs
  # its complete BEAM application graph. `just acceptance-fixtures` also
  # produces gitignored `_build/.../lib/*/ebin` trees for the explicit
  # source-backed development loop and VM-focused tests.
  #
  # Versions track `mise.toml` (OTP 29.0.5, Elixir 1.20.3-otp-29).
  # Update `mix.lock` and rebuild the fixture when either toolchain changes.

  def project do
    [
      app: :dream_acceptance,
      version: "0.1.0",
      elixir: "~> 1.19",
      elixirc_paths: elixirc_paths(),
      start_permanent: false,
      listeners: [Phoenix.CodeReloader],
      deps: deps()
    ]
  end

  defp elixirc_paths do
    case System.get_env("DREAMVM_ACCEPTANCE_RELOAD_SOURCE") do
      nil -> ["lib"]
      path -> ["lib", path]
    end
  end

  # The application callback module + the OTP apps DREAM must start.
  def application do
    [
      mod: {DreamAcceptance.Application, []},
      # :os_mon is started so LiveDashboard's OS-data page is enabled and its
      # cpu_sup/memsup/disksup callback resolves (DREAM serves it natively via
      # the os_mon no-op + its native /proc backend in dreamvm-bif-io).
      extra_applications: [:logger, :os_mon]
    ]
  end

  # Presence ships inside the `:phoenix` package, so it needs no extra dependency.
  # Pins are intentionally loose (`~>`); the committed `mix.lock` pins exactly
  # (regenerate it and re-commit via `just acceptance-fixtures` on a bump).
  defp deps do
    [
      {:phoenix, "~> 1.7"},
      {:phoenix_live_view, "~> 1.0"},
      {:phoenix_pubsub, "~> 2.1"},
      {:jason, "~> 1.4"},
      {:bandit, "~> 1.5"},
      # Observability: LiveDashboard drives the os_mon-backed OS-data page over
      # HTTP. It pulls telemetry_metrics; the
      # OS-data page reads cpu_sup/memsup/disksup, served natively by
      # dreamvm-bif-io. See crates/dreamvm-acceptance/tests/live_dashboard_os_data.rs.
      {:phoenix_live_dashboard, "~> 0.8"},
      {:telemetry_metrics, "~> 1.0"}
    ]
  end
end
