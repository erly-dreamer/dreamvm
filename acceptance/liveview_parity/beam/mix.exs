defmodule Tokenboard.MixProject do
  use Mix.Project

  def project do
    [app: :tokenboard, version: "0.1.0", elixir: "~> 1.19", elixirc_paths: paths(),
     lockfile: System.get_env("DREAMVM_LIVEVIEW_PARITY_LOCK", "mix.lock"), deps: deps()]
  end

  def application do
    [mod: {Tokenboard.Application, []}, extra_applications: [:logger]]
  end

  defp paths do
    paths = ["lib", Path.expand("../../../crates/dreamvm-liveview/sources", __DIR__)]
    if Mix.env() == :test, do: paths ++ ["test_support"], else: paths
  end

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
