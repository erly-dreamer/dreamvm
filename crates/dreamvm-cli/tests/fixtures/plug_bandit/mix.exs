defmodule PlugBandit.MixProject do
  use Mix.Project

  # Minimal Plug + Bandit web stack -- the layer BENEATH Phoenix. Drives a
  # `Plug.Router` served by `Bandit` over plain (non-TLS) HTTP/1.1 on a
  # loopback ephemeral port. The differential test (`dream_plug_bandit_diff.rs`)
  # boots this app under both OTP `elixir` and `dream cli` and diffs the real
  # HTTP request/response cycle (status, headers, body, chunking, keep-alive)
  # so the inet packet-framing / decode_packet / active-socket BIF paths are
  # exercised by a real server with a real consumer.
  #
  # Provisioning per ADR 0010: this `mix.exs` + `lib/*.ex` are committed; the
  # compiled `_build/.../ebin` + `deps/` trees are gitignored and produced by
  # `mix deps.get && mix compile` offline against the hex cache. Versions track
  # `mise.toml` (OTP 29.0.1, Elixir 1.20.0-rc.6-otp-29).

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

  # Pins are tight so offline `mix deps.get` resolves to the exact versions
  # vendored in the hex cache (`~/.hex/packages/hexpm`); a looser constraint
  # resolves to the newest published version which is not on disk.
  defp deps do
    [
      {:plug, "1.19.2"},
      {:bandit, "1.11.1"},
      {:thousand_island, "1.4.3"},
      {:telemetry, "1.4.1"},
      {:jason, "1.4.5"}
    ]
  end
end
