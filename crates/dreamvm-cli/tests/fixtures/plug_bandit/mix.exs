defmodule PlugBandit.MixProject do
  use Mix.Project

  # A small Plug + Bandit application used by the HTTP differential test. The
  # test runs the same request cycle on OTP and DREAM, then compares the result.

  def project do
    [
      app: :plug_bandit,
      version: "0.1.0",
      elixir: "~> 1.19",
      elixirc_paths: ["lib"],
      start_permanent: false,
      deps: deps()
    ]
  end

  def application do
    [
      mod: {PlugBandit.Application, []},
      extra_applications: [:logger]
    ]
  end

  # Exact pins keep offline fixture setup deterministic. Preflight reads the
  # committed lock to make sure every package is in the local Hex cache.
  defp deps do
    [
      {:plug, "1.20.3"},
      {:bandit, "1.11.1"},
      {:thousand_island, "1.4.3"},
      {:telemetry, "1.4.1"},
      {:jason, "1.4.5"}
    ]
  end
end
