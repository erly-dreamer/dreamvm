defmodule DreamAcceptance.MixProject do
  use Mix.Project

  # The DREAM v0.5 acceptance application: a small Phoenix LiveView app that
  # the 3-node acceptance harness (G1) boots across a DREAM cluster.
  #
  # Provisioning is out of VCS per ADR 0010: this `mix.exs` + the `lib/*.ex`
  # source is committed; the compiled `_build/.../lib/*/ebin` tree is
  # gitignored and produced by `just acceptance-fixtures`
  # (`mix deps.get && mix compile`). The acceptance harness points DREAM's
  # code path at the mise OTP/Elixir `lib/*/ebin` dirs plus this app's
  # built `ebin`.
  #
  # Versions track `mise.toml` (OTP 29.0.1, Elixir 1.20.0-rc.6-otp-29). A
  # dependency or toolchain bump is a deliberate change with a fixture regen,
  # never a silent drift (ADR 0008).

  def project do
    [
      app: :dream_acceptance,
      version: "0.1.0",
      elixir: "~> 1.19",
      elixirc_paths: ["lib"],
      start_permanent: false,
      deps: deps()
    ]
  end

  # The application callback module + the OTP apps DREAM must start.
  def application do
    [
      mod: {DreamAcceptance.Application, []},
      # :os_mon is started so LiveDashboard's OS-data page is enabled and its
      # cpu_sup/memsup/disksup callback resolves (DREAM serves it natively via
      # the os_mon no-op + dreamvm-bif-os-mon /proc backend).
      extra_applications: [:logger, :os_mon]
    ]
  end

  # Phoenix + PubSub + Presence are the v0.5 headline. Presence ships inside
  # the `:phoenix` package (Phoenix.Presence), so it needs no extra dep.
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
      # HTTP (the v0.6 observability headline). It pulls telemetry_metrics; the
      # OS-data page reads cpu_sup/memsup/disksup, served natively by
      # dreamvm-bif-os-mon. See acceptance/tests/live_dashboard_os_data.rs.
      {:phoenix_live_dashboard, "~> 0.8"},
      {:telemetry_metrics, "~> 1.0"}
    ]
  end
end
