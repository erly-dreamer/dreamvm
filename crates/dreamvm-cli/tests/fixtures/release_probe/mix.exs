defmodule Relprobe.MixProject do
  use Mix.Project

  # Minimal Elixir app used by `dream_mix_release_embedded_boot.rs` to prove a
  # real `mix release` (mode `:embedded`, the release default) boots end-to-end
  # on DREAM: the app reaches `started`, runtime config from `config/runtime.exs`
  # is applied via `Config.Provider`, and a released module function is callable.
  def project do
    [
      app: :relprobe,
      version: "0.1.0",
      elixir: "~> 1.17",
      start_permanent: true,
      releases: [
        relprobe: [
          include_executables_for: [:unix],
          applications: [relprobe: :permanent]
        ]
      ],
      deps: []
    ]
  end

  def application do
    [
      extra_applications: [:logger],
      mod: {Relprobe.Application, []}
    ]
  end
end
