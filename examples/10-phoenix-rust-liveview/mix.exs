defmodule Pulse.MixProject do
  use Mix.Project

  # An ordinary Phoenix project. The dashboard itself is written in Rust under
  # `native/pulse_views`; `dreamvm` builds that crate and loads it before Mix
  # starts, so this file only lists the Phoenix packages.
  def project do
    [
      app: :pulse,
      version: "0.1.0",
      elixir: "~> 1.20",
      # `dreamvm` puts the `DreamVM.LiveView.Adapter` module on the code path
      # through ERL_LIBS; keep Mix from removing that path at compile time.
      prune_code_paths: false,
      deps: deps()
    ]
  end

  def application do
    [mod: {PulseWeb.Application, []}, extra_applications: [:logger]]
  end

  # `mix.lock` pins the exact releases this example is tested with.
  defp deps do
    [
      {:phoenix, "~> 1.8.17"},
      {:phoenix_live_view, "~> 1.1.34"},
      {:jason, "~> 1.4"},
      {:bandit, "~> 1.5"},
      # HTML parser for Phoenix.LiveViewTest, which the walkthrough uses
      # under `dreamvm run` (dev) as well as `dreamvm test` (test).
      {:lazy_html, "~> 0.1.14", only: [:dev, :test]}
    ]
  end
end
