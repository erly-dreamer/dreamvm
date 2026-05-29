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
  # Versions track `mise.toml` (OTP 28.3, Elixir 1.19.4-otp-28). A dependency
  # or toolchain bump is a deliberate change with a fixture regen, never a
  # silent drift (ADR 0008).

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
      extra_applications: [:logger]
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
      {:bandit, "~> 1.5"}
    ]
  end
end
