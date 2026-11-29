defmodule WebhookHmac.MixProject do
  use Mix.Project

  def project do
    [app: :webhook_hmac, version: "0.1.0", elixir: "~> 1.20", deps: []]
  end

  # The sender side of the walkthrough signs payloads with OTP's `:crypto`.
  def application do
    [extra_applications: [:crypto]]
  end
end
