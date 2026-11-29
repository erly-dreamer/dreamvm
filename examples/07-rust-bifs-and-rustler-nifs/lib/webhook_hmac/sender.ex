defmodule WebhookHmac.Sender do
  @moduledoc """
  Builds deliveries the way a webhook provider sends them, so the walkthrough
  and tests have realistic input.

  A delivery is a map with the HTTP `:headers` (a list of `{name, value}`
  pairs) and the raw `:body`. The provider signs `"<timestamp>.<body>"` with
  HMAC-SHA256 using OTP's `:crypto`, independently of the Rust code that
  checks it.
  """

  def delivery(secret, body, timestamp) do
    %{
      headers: [
        {"Content-Type", "application/json"},
        {"Content-Length", Integer.to_string(byte_size(body))},
        {"Webhook-Signature", signature_header(secret, body, timestamp)}
      ],
      body: body
    }
  end

  def signature_header(secret, body, timestamp) do
    digest = :crypto.mac(:hmac, :sha256, secret, "#{timestamp}.#{body}")
    "t=#{timestamp},v1=#{Base.encode16(digest, case: :lower)}"
  end
end
