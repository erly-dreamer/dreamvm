defmodule Telemock.MixProject do
  use Mix.Project

  def project do
    [
      app: :telemock,
      version: "0.1.0",
      elixir: "~> 1.19",
      elixirc_paths: elixirc_paths(Mix.env()),
      start_permanent: Mix.env() == :prod,
      deps: deps()
    ]
  end

  defp elixirc_paths(:test), do: ["lib", "test/support"]
  defp elixirc_paths(_), do: ["lib"]

  def application do
    [
      extra_applications: [:logger],
      mod: {Telemock.Application, []}
    ]
  end

  # `:telemetry` resolves from the local hex cache offline (HEX_OFFLINE=1).
  # The harness runs `deps.get` before `mix test` on both the oracle and DREAM.
  defp deps do
    [
      {:telemetry, "~> 1.3"}
    ]
  end
end
